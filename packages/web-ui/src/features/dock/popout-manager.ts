// SPDX-License-Identifier: AGPL-3.0-or-later

import type { DockviewApi, DockviewDidDropEvent, IDockviewPanel } from "dockview-react";
import { buildPopoutWindowPath } from "../../platform/window-spec";
import { getWindowBridgeHost, type WindowBridgeHost } from "../../platform/window-bridge";
import {
  isWindowBridgeMessage,
  type WindowBridgeMessage,
} from "../../platform/window-bridge-protocol";
import {
  dockPanelId,
  toDockPanelParams,
  type DockDragPayload,
  type DockPanelParams,
} from "./dock-types";

const CLAIM_CHANNEL_PREFIX = "soramux-dock-claim";
const CLAIM_TIMEOUT_MS = 1_500;
const RELOCATION_TTL_MS = 5_000;

type PanelClaimMessage = Extract<WindowBridgeMessage, { type: "panel:claim" }>;
type PanelClaimAckMessage = Extract<WindowBridgeMessage, { type: "panel:claim-ack" }>;
type PopoutPanelMessage = Extract<
  WindowBridgeMessage,
  { type: "panel:mount" | "panel:retarget-session" }
>;

interface PopoutPanelTransfer {
  readonly panelId: string;
  readonly params: DockPanelParams;
}

interface TrackedPopout {
  readonly windowId: string;
  readonly target: Window;
  panels: readonly PopoutPanelTransfer[];
  readonly groupId?: string;
  readonly activePanelId?: string;
  connected: boolean;
}

interface ChannelLike {
  postMessage(message: unknown): void;
  close(): void;
  onmessage: ((event: MessageEvent<unknown>) => unknown) | null;
}

type ChannelFactory = (name: string) => ChannelLike | undefined;

export interface PopoutHostAdapter {
  readonly workspaceId: string;
  readonly windowId: string;
  registerChildWithId?(target: Window, kind: "popout", windowId: string): string;
  send(windowId: string, message: WindowBridgeMessage): boolean;
  subscribe(listener: (windowId: string, message: WindowBridgeMessage) => void): () => void;
  onDisconnect?(listener: (windowId: string, reason: "closed" | "heartbeat") => void): () => void;
  isChildConnected?(windowId: string): boolean;
}

interface PopoutManagerOptions {
  /** Defaults to the shared `WindowBridgeHost` adapter. */
  readonly host?: PopoutHostAdapter;
  readonly openWindow?: (path: string, target: string, features: string) => Window | null;
  readonly createWindowId?: () => string;
  readonly createChannel?: ChannelFactory;
  readonly claimTimeoutMs?: number;
  readonly pollIntervalMs?: number;
  readonly onPromptMessage?: (message: {
    readonly sessionId: string;
    readonly text: string;
    readonly clusterId: string;
  }) => void;
  /**
   * Local panels removed/re-added by a cross-window claim. Host surfaces use
   * it to keep tracked descriptors and `DockWorkspace` hydration in sync.
   */
  readonly onClaimChanged?: (change: {
    readonly panelId: string;
    readonly params: DockPanelParams;
    readonly added: boolean;
  }) => void;
}

interface PendingClaim {
  readonly resolve: (accepted: boolean, reason?: string) => void;
  readonly timer: ReturnType<typeof setTimeout>;
}

interface PendingRelocation {
  readonly sourceWindowId: string;
  readonly targetWindowId: string;
  readonly panelId: string;
  readonly params: DockPanelParams;
  readonly at: number;
}

function createId(prefix: string): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return `${prefix}-${globalThis.crypto.randomUUID()}`;
  }
  return `${prefix}-${Math.random().toString(36).slice(2)}`;
}

function defaultOpenWindow(path: string, target: string, features: string): Window | null {
  if (typeof globalThis.window === "undefined" || typeof globalThis.window.open !== "function") {
    return null;
  }
  return globalThis.window.open(path, target, features);
}

function defaultChannelFactory(name: string): ChannelLike | undefined {
  if (typeof globalThis.BroadcastChannel !== "function") {
    return undefined;
  }
  return new globalThis.BroadcastChannel(name);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isDockDragPayload(value: unknown): value is DockDragPayload {
  if (!isRecord(value)) {
    return false;
  }
  const params = value.params;
  return (
    typeof value.workspaceId === "string" &&
    value.workspaceId.length > 0 &&
    typeof value.sourceWindowId === "string" &&
    value.sourceWindowId.length > 0 &&
    typeof value.panelId === "string" &&
    value.panelId.length > 0 &&
    isRecord(params) &&
    toDockPanelParams(params) !== undefined
  );
}

function paramsFromPanel(panel: IDockviewPanel): DockPanelParams | undefined {
  const params = panel.params;
  if (!isRecord(params)) {
    return undefined;
  }
  return toDockPanelParams(params);
}

/**
 * Coordinates `window.open` sub-workspaces with the main `DockviewApi`. The
 * host removes a popped-out panel immediately so two PTY views never run
 * controllers for the same panel; on close, dock-back, heartbeat loss, or
 * `pagehide` it re-adds every tracked panel unless another window claimed it.
 *
 * Cross-window claims travel over the dedicated `WindowBridge` port when the
 * peer is reachable and fall back to a `workspaceId`-scoped
 * `BroadcastChannel` otherwise. The main window relays claims between sibling
 * pop-outs so any window can transfer a tab to any other window atomically.
 */
export class PopoutManager {
  readonly #host: PopoutHostAdapter;
  readonly #openWindow: (path: string, target: string, features: string) => Window | null;
  readonly #createWindowId: () => string;
  readonly #claimTimeoutMs: number;
  readonly #pollIntervalMs: number;
  #onPromptMessage: PopoutManagerOptions["onPromptMessage"];
  readonly #onClaimChanged: PopoutManagerOptions["onClaimChanged"];
  readonly #tracked = new Map<string, TrackedPopout>();
  readonly #claimedPanelIds = new Set<string>();
  readonly #pendingClaims = new Map<string, PendingClaim>();
  readonly #pendingRelocations = new Map<string, PendingRelocation>();
  readonly #channel: ChannelLike | undefined;
  readonly #disposers: (() => void)[] = [];
  #hostApi: DockviewApi | undefined;
  #pollTimer: ReturnType<typeof setInterval> | undefined;
  #disposed = false;

  constructor(options: PopoutManagerOptions = {}) {
    this.#host = options.host ?? adaptHost(getWindowBridgeHost());
    this.#openWindow = options.openWindow ?? defaultOpenWindow;
    this.#createWindowId = options.createWindowId ?? (() => createId("popout"));
    this.#claimTimeoutMs = options.claimTimeoutMs ?? CLAIM_TIMEOUT_MS;
    this.#pollIntervalMs = options.pollIntervalMs ?? 1_000;
    this.#onPromptMessage = options.onPromptMessage;
    this.#onClaimChanged = options.onClaimChanged;
    this.#channel = (options.createChannel ?? defaultChannelFactory)(
      `${CLAIM_CHANNEL_PREFIX}:${this.#host.workspaceId}`,
    );
    if (this.#channel !== undefined) {
      this.#channel.onmessage = (event) => {
        this.#handleChannelMessage(event.data);
      };
    }
    this.#disposers.push(
      this.#host.subscribe((windowId, message) => {
        this.#handleHostMessage(windowId, message);
      }),
    );
    if (this.#host.onDisconnect !== undefined) {
      this.#disposers.push(
        this.#host.onDisconnect((windowId, reason) => {
          this.#redockWindow(windowId, reason === "heartbeat" ? "crashed" : "closed");
        }),
      );
    }
    this.#pollTimer = setInterval(() => {
      this.#pollOpenWindows();
    }, this.#pollIntervalMs);
  }

  /** Called by `DockWorkspace.onReady` to bind the live host layout. */
  attachHostApi(api: DockviewApi): void {
    this.#hostApi = api;
  }

  /** Updates the handler invoked when a pop-out posts `panel:send-prompt`. */
  setOnPromptMessage(handler: PopoutManagerOptions["onPromptMessage"]): void {
    this.#onPromptMessage = handler;
  }

  get workspaceId(): string {
    return this.#host.workspaceId;
  }

  get windowId(): string {
    return this.#host.windowId;
  }

  get popoutCount(): number {
    return this.#tracked.size;
  }

  /**
   * Extracts one panel and opens its pop-out synchronously (the caller must
   * invoke this from the click handler so browsers do not block the window).
   */
  popoutPanel(api: DockviewApi, panelId: string): Window | null {
    const panel = api.getPanel(panelId);
    if (panel === undefined) {
      return null;
    }
    const params = paramsFromPanel(panel);
    if (params === undefined) {
      return null;
    }
    this.#hostApi = api;
    const windowId = this.#createWindowId();
    const target = this.#openWindow(
      buildPopoutWindowPath(windowId),
      `soramux-${windowId}`,
      "popup,width=960,height=680",
    );
    if (target === null) {
      return null;
    }
    this.#host.registerChildWithId?.(target, "popout", windowId);
    this.#tracked.set(windowId, {
      windowId,
      target,
      panels: [{ panelId: panel.id, params }],
      connected: false,
    });
    api.removePanel(panel);
    return target;
  }

  /**
   * Opens one window for an entire tab group, preserving tab order and the
   * active panel. The group is removed from the host after `window.open`.
   */
  popoutGroup(api: DockviewApi, groupId: string): Window | null {
    const group = api.groups.find((candidate) => candidate.id === groupId);
    if (group === undefined) {
      return null;
    }
    const panels = group.panels
      .map((panel) => {
        const params = paramsFromPanel(panel);
        return params === undefined ? undefined : { panelId: panel.id, params };
      })
      .filter((entry): entry is PopoutPanelTransfer => entry !== undefined);
    if (panels.length === 0) {
      return null;
    }
    this.#hostApi = api;
    const windowId = this.#createWindowId();
    const target = this.#openWindow(
      buildPopoutWindowPath(windowId),
      `soramux-${windowId}`,
      "popup,width=960,height=680",
    );
    if (target === null) {
      return null;
    }
    this.#host.registerChildWithId?.(target, "popout", windowId);
    this.#tracked.set(windowId, {
      windowId,
      target,
      panels,
      groupId,
      ...(group.activePanel === undefined ? {} : { activePanelId: group.activePanel.id }),
      connected: false,
    });
    api.removeGroup(group);
    return target;
  }

  /**
   * Sends transferred panel descriptors once the child has completed
   * `bridge:hello` → `bridge:init`. Called automatically by the host
   * subscription; exported for deterministic route/composition wiring.
   */
  mountTrackedPanels(windowId: string): boolean {
    const entry = this.#tracked.get(windowId);
    if (entry === undefined) {
      return false;
    }
    const descriptors = entry.panels.map((panel) => panel.params);
    const active = entry.activePanelId;
    const activeParams =
      active === undefined || descriptors.length < 2
        ? undefined
        : entry.panels.find((panel) => panel.panelId === active)?.params;
    const sent = this.#host.send(windowId, {
      type: "panel:mount",
      // Re-appending the active descriptor activates its existing tab in
      // `DockWorkspace` without reordering the group's tabs.
      panels: activeParams === undefined ? descriptors : [...descriptors, activeParams],
    });
    if (sent) {
      entry.connected = true;
    }
    return sent;
  }

  /** Re-docks every panel owned by a window; safe to call more than once. */
  dockBack(windowId: string, reason: "manual" | "closed" | "crashed" = "manual"): boolean {
    return this.#redockWindow(windowId, reason);
  }

  retargetSession(sessionId: string): void {
    for (const entry of this.#tracked.values()) {
      entry.panels = entry.panels.map((transfer) => {
        if (transfer.params.followActiveSession !== true) {
          return transfer;
        }
        const message: PopoutPanelMessage = {
          type: "panel:retarget-session",
          panelId: transfer.panelId,
          sessionId,
          followActiveSession: true,
        };
        this.#host.send(entry.windowId, message);
        return {
          ...transfer,
          params: { ...transfer.params, sessionId, followActiveSession: true },
        };
      });
    }
  }

  /** Handles a drop from another window after dockview declines the transfer. */
  handleExternalDrop(
    api: DockviewApi,
    payload: DockDragPayload,
    event: DockviewDidDropEvent,
  ): void {
    if (
      !isDockDragPayload(payload) ||
      payload.workspaceId !== this.#host.workspaceId ||
      payload.sourceWindowId === this.#host.windowId
    ) {
      return;
    }
    this.#hostApi = api;
    const groupId = event.group?.id ?? api.groups[0]?.id;
    void this.claimPanel(payload, groupId);
  }

  /**
   * Atomic cross-window transfer. The destination asks the owning window to
   * release the panel; only after a positive `panel:claim-ack` does it insert
   * the panel locally, so a failed/timed-out transfer leaves the original
   * window untouched.
   */
  async claimPanel(source: DockDragPayload, referenceGroupId?: string): Promise<boolean> {
    if (source.workspaceId !== this.#host.workspaceId) {
      return false;
    }
    if (source.sourceWindowId === this.#host.windowId) {
      return this.#insertPanel(source.params, referenceGroupId);
    }
    if (this.#hostApi === undefined) {
      return false;
    }
    const result = await this.#requestClaim(source);
    if (!result.accepted) {
      return false;
    }
    return this.#insertPanel(source.params, referenceGroupId);
  }

  dispose(): void {
    if (this.#disposed) {
      return;
    }
    this.#disposed = true;
    for (const disposer of this.#disposers) {
      disposer();
    }
    this.#disposers.length = 0;
    if (this.#pollTimer !== undefined) {
      clearInterval(this.#pollTimer);
      this.#pollTimer = undefined;
    }
    if (this.#channel !== undefined) {
      this.#channel.onmessage = null;
      this.#channel.close();
    }
    for (const pending of this.#pendingClaims.values()) {
      clearTimeout(pending.timer);
      pending.resolve(false, "disposed");
    }
    this.#pendingClaims.clear();
    this.#pendingRelocations.clear();
    this.#tracked.clear();
  }

  #handleHostMessage(windowId: string, message: WindowBridgeMessage): void {
    const entry = this.#tracked.get(windowId);
    switch (message.type) {
      case "panel:mount":
      case "window:state":
        if (entry !== undefined && !entry.connected) {
          entry.connected = true;
          this.mountTrackedPanels(windowId);
        }
        break;
      case "panel:dock-back":
        if (message.workspaceId === this.#host.workspaceId) {
          this.#redockWindow(windowId, message.reason);
        }
        break;
      case "panel:closed":
        this.#redockWindow(windowId, "closed");
        break;
      case "panel:claim":
        this.#handleClaim(message, true);
        break;
      case "panel:claim-ack":
        this.#handleClaimAck(message, true);
        break;
      case "panel:send-prompt":
        this.#onPromptMessage?.({
          sessionId: message.sessionId,
          text: message.text,
          clusterId: message.clusterId,
        });
        break;
      default:
        break;
    }
  }

  #handleChannelMessage(data: unknown): void {
    if (
      !isWindowBridgeMessage(data) ||
      (data.type !== "panel:claim" && data.type !== "panel:claim-ack") ||
      data.workspaceId !== this.#host.workspaceId
    ) {
      return;
    }
    if (data.type === "panel:claim") {
      this.#handleClaim(data, false);
      return;
    }
    this.#handleClaimAck(data, false);
  }

  #handleClaim(message: PanelClaimMessage, viaHost: boolean): void {
    if (message.workspaceId !== this.#host.workspaceId) {
      return;
    }
    if (message.sourceWindowId !== this.#host.windowId) {
      if (message.targetWindowId === this.#host.windowId) {
        // This manager is the claim destination; it never releases its own
        // copy. Ignore the echo of the request it just sent.
        return;
      }
      this.#pendingRelocations.set(`${message.targetWindowId}:${message.panelId}`, {
        sourceWindowId: message.sourceWindowId,
        targetWindowId: message.targetWindowId,
        panelId: message.panelId,
        params: message.descriptor,
        at: Date.now(),
      });
      if (!viaHost) {
        // BroadcastChannel messages already reach every same-workspace
        // context; re-forwarding them would produce a duplicate release/ack
        // race.
        return;
      }
      // The main window relays sibling pop-out claims; peers without a
      // tracked child path fall back to the workspace-scoped channel.
      if (!this.#forwardClaim(message)) {
        this.#postChannel(message);
      }
      return;
    }
    const accepted = this.#releasePanel(message.panelId);
    if (accepted) {
      this.#transferOwnership(message.panelId, message.descriptor, message.targetWindowId);
    }
    this.#sendClaimAck(message.targetWindowId, message.panelId, accepted);
  }

  #forwardClaim(message: PanelClaimMessage): boolean {
    if (!this.#tracked.has(message.sourceWindowId)) {
      return false;
    }
    return this.#host.send(message.sourceWindowId, message);
  }

  #handleClaimAck(message: PanelClaimAckMessage, viaHost: boolean): void {
    if (message.workspaceId !== this.#host.workspaceId) {
      return;
    }
    const relocation = this.#pendingRelocations.get(`${message.targetWindowId}:${message.panelId}`);
    if (relocation !== undefined) {
      this.#pendingRelocations.delete(`${message.targetWindowId}:${message.panelId}`);
      if (message.accepted) {
        this.#transferOwnership(relocation.panelId, relocation.params, relocation.targetWindowId);
      }
    }
    if (message.targetWindowId === this.#host.windowId) {
      if (message.accepted) {
        this.#removeTrackedPanel(message.panelId);
      }
      this.#resolveClaim(message.panelId, message.accepted, message.reason);
      return;
    }
    if (viaHost && this.#tracked.has(message.targetWindowId)) {
      this.#host.send(message.targetWindowId, message);
    }
  }

  #resolveClaim(panelId: string, accepted: boolean, reason?: string): void {
    const pending = this.#pendingClaims.get(panelId);
    if (pending === undefined) {
      return;
    }
    this.#pendingClaims.delete(panelId);
    clearTimeout(pending.timer);
    pending.resolve(accepted, reason);
  }

  #transferOwnership(panelId: string, params: DockPanelParams, targetWindowId: string): void {
    for (const entry of this.#tracked.values()) {
      entry.panels = entry.panels.filter((transfer) => transfer.panelId !== panelId);
    }
    const target = this.#tracked.get(targetWindowId);
    if (target === undefined) {
      this.#claimedPanelIds.delete(panelId);
      return;
    }
    if (!target.panels.some((transfer) => transfer.panelId === panelId)) {
      target.panels = [...target.panels, { panelId, params }];
    }
    this.#claimedPanelIds.delete(panelId);
  }

  #removeTrackedPanel(panelId: string): void {
    for (const entry of this.#tracked.values()) {
      entry.panels = entry.panels.filter((transfer) => transfer.panelId !== panelId);
    }
  }

  #sendClaimAck(windowId: string, panelId: string, accepted: boolean): void {
    const ack: PanelClaimAckMessage = {
      type: "panel:claim-ack",
      workspaceId: this.#host.workspaceId,
      panelId,
      targetWindowId: windowId,
      accepted,
      ...(accepted ? {} : { reason: "panel is not owned by source window" }),
    };
    if (!this.#sendToWindow(windowId, ack)) {
      this.#postChannel(ack);
    }
  }

  #requestClaim(source: DockDragPayload): Promise<{ accepted: boolean; reason?: string }> {
    const message: PanelClaimMessage = {
      type: "panel:claim",
      workspaceId: this.#host.workspaceId,
      sourceWindowId: source.sourceWindowId,
      panelId: source.panelId,
      targetWindowId: this.#host.windowId,
      descriptor: source.params,
    };
    return new Promise((resolve) => {
      const timer = setTimeout(() => {
        const pending = this.#pendingClaims.get(source.panelId);
        if (pending !== undefined) {
          this.#pendingClaims.delete(source.panelId);
          pending.resolve(false, "timeout");
        }
      }, this.#claimTimeoutMs);
      this.#pendingClaims.set(source.panelId, {
        resolve: (accepted, reason) => {
          resolve({ accepted, ...(reason === undefined ? {} : { reason }) });
        },
        timer,
      });
      if (!this.#sendToWindow(source.sourceWindowId, message)) {
        this.#postChannel(message);
      }
    });
  }

  #sendToWindow(windowId: string, message: WindowBridgeMessage): boolean {
    if (windowId === this.#host.windowId) {
      return false;
    }
    return this.#host.send(windowId, message);
  }

  #postChannel(message: WindowBridgeMessage): void {
    this.#channel?.postMessage(message);
  }

  #insertPanel(params: DockPanelParams, referenceGroupId?: string): boolean {
    const api = this.#hostApi;
    if (api === undefined) {
      return false;
    }
    const panelId = dockPanelId(params.kind, params.instanceId);
    this.#claimedPanelIds.delete(panelId);
    const existing = api.getPanel(panelId);
    if (existing !== undefined) {
      existing.api.setActive();
      return true;
    }
    const referenceGroup =
      referenceGroupId === undefined
        ? undefined
        : api.groups.find((group) => group.id === referenceGroupId);
    api.addPanel({
      id: panelId,
      component: params.kind,
      ...(params.title === undefined ? {} : { title: params.title }),
      params,
      ...(params.kind === "terminal" || params.kind === "transcript"
        ? { renderer: "always" as const }
        : {}),
      ...(referenceGroup === undefined
        ? {}
        : { position: { referenceGroup, direction: "within" as const } }),
    });
    this.#onClaimChanged?.({ panelId, params, added: true });
    return true;
  }

  #releasePanel(panelId: string): boolean {
    const api = this.#hostApi;
    const panel = api?.getPanel(panelId);
    if (api === undefined || panel === undefined) {
      return false;
    }
    api.removePanel(panel);
    this.#claimedPanelIds.add(panelId);
    const params = paramsFromPanel(panel);
    if (params !== undefined) {
      this.#onClaimChanged?.({ panelId, params, added: false });
    }
    return true;
  }

  #pollOpenWindows(): void {
    if (this.#disposed) {
      return;
    }
    const now = Date.now();
    for (const entry of this.#tracked.values()) {
      if (entry.target.closed) {
        this.#redockWindow(entry.windowId, "closed");
        continue;
      }
      const connected = this.#host.isChildConnected?.(entry.windowId);
      if (entry.connected && connected === false) {
        this.#redockWindow(entry.windowId, "crashed");
      } else if (!entry.connected && connected === true) {
        entry.connected = true;
        this.mountTrackedPanels(entry.windowId);
      }
    }
    for (const [key, relocation] of this.#pendingRelocations) {
      if (now - relocation.at >= RELOCATION_TTL_MS) {
        this.#pendingRelocations.delete(key);
      }
    }
  }

  #redockWindow(windowId: string, reason: "manual" | "closed" | "crashed"): boolean {
    const entry = this.#tracked.get(windowId);
    if (entry === undefined) {
      return false;
    }
    this.#tracked.delete(windowId);
    for (const transfer of entry.panels) {
      if (!this.#claimedPanelIds.has(transfer.panelId)) {
        this.#insertPanel(transfer.params);
      }
    }
    if (this.#tracked.size === 0) {
      this.#claimedPanelIds.clear();
    }
    if (reason !== "manual" && !entry.target.closed && typeof entry.target.close === "function") {
      entry.target.close();
    }
    return true;
  }
}

function adaptHost(host: WindowBridgeHost): PopoutHostAdapter {
  return {
    workspaceId: host.workspaceId,
    windowId: host.windowId,
    registerChildWithId(target, kind, windowId) {
      return host.registerChildWithId(target, kind, windowId);
    },
    send(windowId, message) {
      return host.send(windowId, message);
    },
    subscribe(listener) {
      return host.subscribe(listener);
    },
    isChildConnected(windowId) {
      return host.getChild(windowId) !== undefined;
    },
    onDisconnect() {
      // `WindowBridgeHost` currently surfaces disconnect through its
      // constructor option only; polling above covers `popup.closed` and
      // heartbeat loss without mutating the Wave 1 API.
      return () => undefined;
    },
  };
}
