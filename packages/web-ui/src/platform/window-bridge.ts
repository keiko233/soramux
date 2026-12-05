// SPDX-License-Identifier: AGPL-3.0-or-later

import { setBearerToken } from "../api/transport";
import { applyLocaleLocally } from "./locale";
import {
  createWindowBridgeInit,
  isWindowBridgeHello,
  isWindowBridgeInit,
  isWindowBridgeMessage,
  type WindowBridgeChildKind,
  type WindowBridgeChildRuntime,
  type WindowBridgeChildTarget,
  type WindowBridgeHostConfig,
  type WindowBridgeInit,
  type WindowBridgeMessage,
} from "./window-bridge-protocol";

export type WindowBridgeHostMessageListener = (
  windowId: string,
  message: WindowBridgeMessage,
) => void;
export type WindowBridgeClientMessageListener = (message: WindowBridgeMessage) => void;

export interface WindowBridgeHostOptions extends WindowBridgeHostConfig {
  readonly onMessage?: WindowBridgeHostMessageListener;
  readonly onConnect?: (child: WindowBridgeChildRuntime) => void;
  readonly onDisconnect?: (windowId: string, reason: "closed" | "heartbeat") => void;
}

export interface WindowBridgeClientOptions {
  readonly windowId: string;
  readonly kind?: WindowBridgeChildKind;
  readonly onMessage?: WindowBridgeClientMessageListener;
  readonly onAuthToken?: (token: string) => void;
  readonly handshakeTimeoutMs?: number;
}

interface HostChildEntry {
  readonly windowId: string;
  readonly target: WindowBridgeChildTarget;
  readonly port: MessagePort;
  readonly runtime: WindowBridgeChildRuntime;
  heartbeatNonce: number;
  heartbeatMisses: number;
  closed: boolean;
}

interface HostTargetRecord {
  readonly windowId: string;
  readonly target: WindowBridgeChildTarget;
  readonly expiresAt: number;
}

function createId(prefix: string): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return `${prefix}-${globalThis.crypto.randomUUID()}`;
  }
  return `${prefix}-${Math.random().toString(36).slice(2)}`;
}

function isWindowLike(value: unknown): value is Window {
  if (typeof value !== "object" || value === null) {
    return false;
  }
  const candidate = value as { postMessage?: unknown; closed?: unknown };
  return (
    typeof candidate.postMessage === "function" &&
    (candidate.closed === undefined || typeof candidate.closed === "boolean")
  );
}

/**
 * Host side of the unified same-origin control plane. It accepts registered
 * iframe/pop-up windows, upgrades `bridge:hello` to a dedicated
 * `MessageChannel`, transfers the bearer token in memory (never in URLs),
 * heartbeats children, and relays typed panel/auth messages.
 */
export class WindowBridgeHost {
  readonly #options: WindowBridgeHostOptions;
  readonly #children = new Map<string, HostChildEntry>();
  readonly #pendingTargets = new Map<string, HostTargetRecord>();
  readonly #listeners = new Set<WindowBridgeHostMessageListener>();
  readonly #origin: string;
  #clusterId: string;
  #locale: string;
  #pollTimer: ReturnType<typeof setInterval> | undefined;
  #heartbeatTimer: ReturnType<typeof setInterval> | undefined;
  #heartbeatNonce = 0;
  #closed = false;
  #pendingRegistrationCounter = 0;

  constructor(options: WindowBridgeHostOptions) {
    this.#options = options;
    this.#clusterId = options.clusterId;
    this.#locale = options.locale;
    this.#origin =
      typeof globalThis.location !== "undefined" ? globalThis.location.origin : "http://localhost";
    globalThis.window?.addEventListener("message", this.#onWindowMessage);
    this.#pollTimer = setInterval(() => {
      this.#pollChildren();
    }, options.pollIntervalMs ?? 1_000);
    this.#heartbeatTimer = setInterval(() => {
      this.#heartbeat();
    }, options.heartbeatIntervalMs ?? 5_000);
  }

  get workspaceId(): string {
    return this.#options.workspaceId;
  }

  get windowId(): string {
    return this.#options.windowId;
  }

  /**
   * Registers an expected child before its `bridge:hello`. The exact source
   * identity still gates the handshake; the registration only bounds which
   * windows may ever connect.
   */
  registerChild(target: Window, kind: WindowBridgeChildKind, windowId?: string): void {
    this.#pendingRegistrationCounter += 1;
    this.#pendingTargets.set(windowId ?? `${kind}-${this.#pendingRegistrationCounter}`, {
      windowId: windowId ?? `${kind}-${this.#pendingRegistrationCounter}`,
      target: { kind, window: target },
      expiresAt: Date.now() + 60_000,
    });
  }

  /**
   * Registers a child and returns the handshake window id the host expects.
   * The child must use the same id in its `bridge:hello`; callers rendering an
   * iframe or pop-out can pass a stable id derived from the panel/window spec.
   */
  registerChildWithId(target: Window, kind: WindowBridgeChildKind, windowId: string): string {
    this.registerChild(target, kind, windowId);
    return windowId;
  }

  unregisterChild(windowId: string): void {
    this.#pendingTargets.delete(windowId);
    const child = this.#children.get(windowId);
    if (child !== undefined) {
      this.#disconnectChild(child, "closed");
    }
  }

  subscribe(listener: WindowBridgeHostMessageListener): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  getChild(windowId: string): WindowBridgeChildRuntime | undefined {
    return this.#children.get(windowId)?.runtime;
  }

  send(windowId: string, message: WindowBridgeMessage): boolean {
    const child = this.#children.get(windowId);
    if (child === undefined || child.closed) {
      return false;
    }
    child.port.postMessage(message);
    return true;
  }

  broadcast(message: WindowBridgeMessage, exceptWindowId?: string): void {
    for (const child of this.#children.values()) {
      if (!child.closed && child.windowId !== exceptWindowId) {
        child.port.postMessage(message);
      }
    }
  }

  updateAuthToken(token: string): void {
    if (token.length === 0) {
      return;
    }
    this.broadcast({ type: "auth:token-updated", token });
  }

  updateCluster(clusterId: string): void {
    if (clusterId.length === 0) {
      return;
    }
    this.#clusterId = clusterId;
  }

  updateLocale(locale: string): void {
    if (locale.length === 0) {
      return;
    }
    this.#locale = locale;
  }

  focus(windowId: string): boolean {
    const child = this.#children.get(windowId);
    if (child === undefined) {
      return false;
    }
    child.target.window.focus();
    return true;
  }

  close(windowId: string): boolean {
    const child = this.#children.get(windowId);
    if (child === undefined) {
      return false;
    }
    child.target.window.close();
    this.#disconnectChild(child, "closed");
    return true;
  }

  closeAll(): void {
    for (const child of this.#children.values()) {
      child.port.postMessage({ type: "window:close", windowId: child.windowId });
    }
  }

  dispose(): void {
    this.#closed = true;
    globalThis.window?.removeEventListener("message", this.#onWindowMessage);
    if (this.#pollTimer !== undefined) {
      clearInterval(this.#pollTimer);
      this.#pollTimer = undefined;
    }
    if (this.#heartbeatTimer !== undefined) {
      clearInterval(this.#heartbeatTimer);
      this.#heartbeatTimer = undefined;
    }
    for (const child of this.#children.values()) {
      child.port.close();
    }
    this.#children.clear();
    this.#pendingTargets.clear();
    this.#listeners.clear();
  }

  #onWindowMessage = (event: MessageEvent<unknown>): void => {
    if (this.#closed || event.origin !== this.#origin || !isWindowBridgeHello(event.data)) {
      return;
    }
    const target = this.#matchTarget(event.source);
    if (target === undefined) {
      return;
    }
    if (this.#children.has(target.windowId)) {
      return;
    }
    const channel = new MessageChannel();
    const { port1, port2 } = channel;
    const entry = this.#createEntry(target.windowId, target.target, port1);
    this.#children.set(target.windowId, entry);
    this.#pendingTargets.delete(target.windowId);
    const init = createWindowBridgeInit(
      { ...this.#options, clusterId: this.#clusterId, locale: this.#locale },
      target.windowId,
      this.#options.readAuthToken?.(),
    );
    const source = target.target.window;
    source.postMessage(init, this.#origin, [port2]);
    this.#options.onConnect?.(entry.runtime);
    this.#emitMessage(target.windowId, {
      type: "window:state",
      windowId: target.windowId,
      focused: true,
    });
  };

  #matchTarget(source: unknown): HostTargetRecord | undefined {
    if (!isWindowLike(source)) {
      return undefined;
    }
    for (const [key, existing] of this.#pendingTargets) {
      if (existing.target.window === source) {
        this.#pendingTargets.delete(key);
        return existing;
      }
    }
    return undefined;
  }

  #createEntry(
    windowId: string,
    target: WindowBridgeChildTarget,
    port: MessagePort,
  ): HostChildEntry {
    const entry: HostChildEntry = {
      windowId,
      target,
      port,
      runtime: {
        windowId,
        kind: target.kind,
        send: (message: WindowBridgeMessage) => {
          port.postMessage(message);
        },
        close: () => {
          target.window.close();
          this.#disconnectChild(entry, "closed");
        },
        isClosed: () => entry.closed,
      } satisfies WindowBridgeChildRuntime,
      heartbeatNonce: 0,
      heartbeatMisses: 0,
      closed: false,
    } satisfies HostChildEntry;
    port.onmessage = (event) => {
      this.#handleChildMessage(entry, event.data);
    };
    port.start();
    return entry;
  }

  #handleChildMessage(entry: HostChildEntry, data: unknown): void {
    if (entry.closed || !isWindowBridgeMessage(data)) {
      return;
    }
    switch (data.type) {
      case "bridge:ping":
        entry.port.postMessage({ type: "bridge:pong", nonce: data.nonce });
        return;
      case "bridge:pong":
        if (data.nonce === entry.heartbeatNonce) {
          entry.heartbeatMisses = 0;
        }
        return;
      case "auth:token-updated":
        return;
      case "panel:closed":
        this.#disconnectChild(entry, "closed");
        this.#emitMessage(entry.windowId, data);
        return;
      default:
        this.#emitMessage(entry.windowId, data);
    }
  }

  #pollChildren(): void {
    for (const child of this.#children.values()) {
      if (child.target.window.closed) {
        this.#disconnectChild(child, "closed");
      }
    }
    const now = Date.now();
    for (const [windowId, pending] of this.#pendingTargets) {
      if (now > pending.expiresAt) {
        this.#pendingTargets.delete(windowId);
      }
    }
  }

  #heartbeat(): void {
    this.#heartbeatNonce += 1;
    for (const child of this.#children.values()) {
      if (child.closed) {
        continue;
      }
      child.heartbeatNonce = this.#heartbeatNonce;
      child.port.postMessage({ type: "bridge:ping", nonce: this.#heartbeatNonce });
      child.heartbeatMisses += 1;
      if (child.heartbeatMisses > 2) {
        this.#disconnectChild(child, "heartbeat");
      }
    }
  }

  #disconnectChild(entry: HostChildEntry, reason: "closed" | "heartbeat"): void {
    if (entry.closed) {
      return;
    }
    entry.closed = true;
    entry.port.onmessage = null;
    entry.port.close();
    this.#children.delete(entry.windowId);
    this.#options.onDisconnect?.(entry.windowId, reason);
  }

  #emitMessage(windowId: string, message: WindowBridgeMessage): void {
    this.#options.onMessage?.(windowId, message);
    for (const listener of this.#listeners) {
      listener(windowId, message);
    }
  }
}

/**
 * Child side of the unified control plane. Discovers `window.parent` (iframe)
 * or `window.opener` (pop-out), sends `bridge:hello`, adopts the transferred
 * `MessagePort`, stores any handed-off bearer token in tab memory/session
 * storage, and exposes typed send/subscribe helpers.
 */
export class WindowBridgeClient {
  readonly #options: WindowBridgeClientOptions;
  readonly #listeners = new Set<WindowBridgeClientMessageListener>();
  readonly #authTokenListeners = new Set<(token: string) => void>();
  readonly #origin: string;
  #windowId: string;
  #host: Window | undefined;
  #port: MessagePort | undefined;
  #init: WindowBridgeInit | undefined;
  #handshakeTimer: ReturnType<typeof setTimeout> | undefined;
  #pageHideHandler: (() => void) | undefined;
  #closed = false;

  constructor(options: WindowBridgeClientOptions) {
    this.#options = {
      kind: detectChildKind(),
      ...options,
    };
    this.#windowId = this.#options.windowId;
    this.#origin =
      typeof globalThis.location !== "undefined" ? globalThis.location.origin : "http://localhost";
    this.#host = findHostWindow(this.#options.kind ?? "iframe");
    globalThis.window?.addEventListener("message", this.#onWindowMessage);
    this.#pageHideHandler = () => {
      this.send({ type: "panel:closed", windowId: this.#windowId, panelIds: [] });
    };
    globalThis.window?.addEventListener("pagehide", this.#pageHideHandler);
    globalThis.window?.addEventListener("load", this.#sendHello);
    this.#sendHello();
  }

  get windowId(): string {
    return this.#windowId;
  }

  get workspaceId(): string | undefined {
    return this.#init?.workspaceId;
  }

  get hostWindowId(): string | undefined {
    return this.#init?.hostWindowId;
  }

  get clusterId(): string | undefined {
    return this.#init?.clusterId;
  }

  get locale(): string | undefined {
    return this.#init?.locale;
  }

  get connected(): boolean {
    return this.#init !== undefined;
  }

  send(message: WindowBridgeMessage): boolean {
    if (this.#port === undefined) {
      return false;
    }
    this.#port.postMessage(message);
    return true;
  }

  subscribe(listener: WindowBridgeClientMessageListener): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  onAuthToken(listener: (token: string) => void): () => void {
    this.#authTokenListeners.add(listener);
    return () => {
      this.#authTokenListeners.delete(listener);
    };
  }

  close(): void {
    this.#closed = true;
    if (this.#handshakeTimer !== undefined) {
      clearTimeout(this.#handshakeTimer);
      this.#handshakeTimer = undefined;
    }
    globalThis.window?.removeEventListener("message", this.#onWindowMessage);
    globalThis.window?.removeEventListener("load", this.#sendHello);
    if (this.#pageHideHandler !== undefined) {
      globalThis.window?.removeEventListener("pagehide", this.#pageHideHandler);
      this.#pageHideHandler = undefined;
    }
    this.#port?.close();
    this.#port = undefined;
    this.#listeners.clear();
    this.#authTokenListeners.clear();
  }

  #sendHello(): void {
    const host = this.#host;
    if (host === undefined || host.closed) {
      return;
    }
    const hello = {
      tag: "soramux:bridge-handshake" as const,
      type: "bridge:hello" as const,
      windowId: this.#windowId,
      kind: this.#options.kind ?? "iframe",
    };
    host.postMessage(hello, this.#origin);
    this.#handshakeTimer = setTimeout(() => {
      this.#sendHello();
    }, this.#options.handshakeTimeoutMs ?? 1_000);
  }

  #onWindowMessage = (event: MessageEvent<unknown>): void => {
    if (
      this.#closed ||
      event.origin !== this.#origin ||
      event.source !== this.#host ||
      !isWindowBridgeInit(event.data)
    ) {
      return;
    }
    const init = event.data;
    const port = event.ports[0];
    if (port === undefined) {
      return;
    }
    if (this.#handshakeTimer !== undefined) {
      clearTimeout(this.#handshakeTimer);
      this.#handshakeTimer = undefined;
    }
    this.#windowId = init.windowId;
    this.#init = init;
    this.#port = port;
    port.onmessage = (messageEvent) => {
      if (isWindowBridgeMessage(messageEvent.data)) {
        this.#handleMessage(messageEvent.data);
      }
    };
    port.start();
    if (init.authToken !== undefined && init.authToken.length > 0) {
      setBearerToken(init.authToken);
      this.#options.onAuthToken?.(init.authToken);
      for (const listener of this.#authTokenListeners) {
        listener(init.authToken);
      }
    }
    if (init.locale.length > 0) {
      applyLocaleLocally(init.locale);
    }
    if (init.initialPayload !== undefined) {
      this.#handleMessage(init.initialPayload);
    }
  };

  #handleMessage(message: WindowBridgeMessage): void {
    switch (message.type) {
      case "auth:token-updated":
        setBearerToken(message.token);
        this.#options.onAuthToken?.(message.token);
        for (const listener of this.#authTokenListeners) {
          listener(message.token);
        }
        break;
      case "bridge:ping":
        this.send({ type: "bridge:pong", nonce: message.nonce });
        break;
      case "window:close":
        window.close();
        break;
      case "window:focus":
        window.focus();
        break;
      default:
        break;
    }
    for (const listener of this.#listeners) {
      listener(message);
    }
  }
}

function detectChildKind(): WindowBridgeChildKind {
  if (typeof globalThis.window === "undefined") {
    return "iframe";
  }
  if (globalThis.window.opener !== null && globalThis.window.opener !== globalThis.window) {
    return "popout";
  }
  return "iframe";
}

function findHostWindow(kind: WindowBridgeChildKind): Window | undefined {
  if (typeof globalThis.window === "undefined") {
    return undefined;
  }
  if (kind === "popout") {
    const opener = globalThis.window.opener;
    if (isWindowLike(opener) && !opener.closed) {
      return opener;
    }
    return undefined;
  }
  if (globalThis.window.parent !== globalThis.window) {
    return globalThis.window.parent;
  }
  return undefined;
}

interface SharedHostEntry {
  readonly host: WindowBridgeHost;
  readonly options: WindowBridgeHostOptions;
}

let sharedHost: SharedHostEntry | undefined;

/**
 * Returns the one host for this window. `workspaceId`/`windowId` are generated
 * on first use for the Main window; child windows can pass the ids from their
 * route/host handshake when the pop-out slice lands.
 */
export function getWindowBridgeHost(
  options: Partial<WindowBridgeHostOptions> = {},
): WindowBridgeHost {
  if (sharedHost === undefined) {
    const hostOptions: WindowBridgeHostOptions = {
      workspaceId: options.workspaceId ?? createId("workspace"),
      windowId: options.windowId ?? createId("window"),
      clusterId: options.clusterId ?? "local",
      locale: options.locale ?? "en",
      ...options,
    };
    sharedHost = {
      host: new WindowBridgeHost(hostOptions),
      options: hostOptions,
    };
  }
  return sharedHost.host;
}

/** Test-only reset for the process-wide host. */
export function resetWindowBridgeForTest(): void {
  sharedHost?.host.dispose();
  sharedHost = undefined;
}

const sharedClientWindowId = createId("window");
let sharedClient: WindowBridgeClient | undefined;

/**
 * Returns the one child bridge for this browsing context. Top-level windows
 * receive `undefined` because they have no `parent`/`opener` to attach to.
 */
export function getWindowBridgeClient(): WindowBridgeClient | undefined {
  if (sharedClient !== undefined) {
    return sharedClient;
  }
  if (typeof globalThis.window === "undefined") {
    return undefined;
  }
  const kind = detectChildKind();
  const host = findHostWindow(kind);
  if (host === undefined) {
    return undefined;
  }
  ensureSharedClient(sharedClientWindowId, kind);
  return sharedClient;
}

function ensureSharedClient(windowId: string, kind: WindowBridgeChildKind): WindowBridgeClient {
  if (sharedClient !== undefined) {
    return sharedClient;
  }
  sharedClient = new WindowBridgeClient({ windowId, kind });
  return sharedClient;
}

/**
 * Embedded panes know their host-assigned id from `WindowPane`, so they can
 * start the handshake before `useWindowLifecycle` runs and reuse the same id
 * when the shared client is created.
 */
export function connectWindowBridgeClient(windowId: string, kind: WindowBridgeChildKind): void {
  if (typeof globalThis.window === "undefined") {
    return;
  }
  ensureSharedClient(windowId, kind);
}

/** Test-only reset for the process-wide child bridge. */
export function resetWindowBridgeClientForTest(): void {
  sharedClient?.close();
  sharedClient = undefined;
}
