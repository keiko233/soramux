// SPDX-License-Identifier: AGPL-3.0-or-later

import type { DockviewApi, IDockviewPanel } from "dockview-react";
import { describe, expect, it, vi } from "vitest";
import { dockPanelId, type DockPanelParams } from "./dock-types";
import { PopoutManager } from "./popout-manager";
import type { WindowBridgeMessage } from "../../platform/window-bridge-protocol";

interface FakePanel {
  readonly id: string;
  readonly params: DockPanelParams;
  readonly groupId: string;
  readonly api: {
    setActive: () => void;
  };
}

interface FakeApi {
  readonly api: DockviewApi;
  readonly current: FakePanel[];
  readonly removed: string[];
  readonly removedGroups: string[];
  readonly added: { id: string; params: DockPanelParams }[];
}

function makeApi(
  panels: readonly FakePanel[],
  groupIds: readonly string[] = ["group-a", "group-b"],
): FakeApi {
  const current = [...panels];
  const removed: string[] = [];
  const removedGroups: string[] = [];
  const added: { id: string; params: DockPanelParams }[] = [];
  const api = {
    get panels() {
      return current;
    },
    groups: groupIds.map((id) => ({
      id,
      get panels() {
        return current.filter((entry) => entry.groupId === id);
      },
    })),
    getPanel: (id: string) => current.find((entry) => entry.id === id),
    addPanel: (options: { id: string; params: DockPanelParams }) => {
      added.push({ id: options.id, params: options.params });
      const created = {
        id: options.id,
        params: options.params,
        groupId: "group-a",
        api: { setActive: vi.fn() },
      };
      current.push(created);
      return created;
    },
    removePanel: (target: IDockviewPanel) => {
      removed.push(target.id);
      const index = current.findIndex((entry) => entry.id === target.id);
      if (index >= 0) {
        current.splice(index, 1);
      }
      return target;
    },
    removeGroup: (group: { id: string }) => {
      removedGroups.push(group.id);
      for (let index = current.length - 1; index >= 0; index -= 1) {
        if (current[index]?.groupId === group.id) {
          current.splice(index, 1);
        }
      }
    },
  } as unknown as DockviewApi;
  return { api, current, removed, removedGroups, added };
}

interface FakeHost {
  readonly workspaceId: string;
  readonly windowId: string;
  readonly sent: { windowId: string; message: unknown }[];
  readonly registerChildWithId: (target: Window, kind: "popout", windowId: string) => string;
  send: (windowId: string, message: WindowBridgeMessage) => boolean;
  readonly subscribe: (
    listener: (windowId: string, message: WindowBridgeMessage) => void,
  ) => () => void;
  readonly onDisconnect: (
    listener: (windowId: string, reason: "closed" | "heartbeat") => void,
  ) => () => void;
  readonly emit: (windowId: string, message: unknown) => void;
  readonly disconnect: (windowId: string) => void;
}

function makeHost(workspaceId = "workspace-1", windowId = "window-main"): FakeHost {
  const listeners = new Set<(windowId: string, message: WindowBridgeMessage) => void>();
  const disconnectListeners = new Set<(windowId: string, reason: "closed" | "heartbeat") => void>();
  const sent: { windowId: string; message: unknown }[] = [];
  return {
    workspaceId,
    windowId,
    sent,
    registerChildWithId: (_target, _kind, childWindowId) => childWindowId,
    send: (targetWindowId, message) => {
      sent.push({ windowId: targetWindowId, message });
      return true;
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    onDisconnect: (listener) => {
      disconnectListeners.add(listener);
      return () => {
        disconnectListeners.delete(listener);
      };
    },
    emit: (targetWindowId, message) => {
      for (const listener of listeners) {
        listener(targetWindowId, message as WindowBridgeMessage);
      }
    },
    disconnect: (targetWindowId) => {
      for (const listener of disconnectListeners) {
        listener(targetWindowId, "closed");
      }
    },
  };
}

function panel(kind: DockPanelParams["kind"], instanceId: string): FakePanel {
  return {
    id: dockPanelId(kind, instanceId),
    params: { kind, sessionId: "session-1", instanceId },
    groupId: "group-a",
    api: { setActive: vi.fn() },
  };
}

function fakeWindow(): Window {
  return { closed: false, close: vi.fn() } as unknown as Window;
}

function createManager(host: FakeHost, windowId: string): PopoutManager {
  return new PopoutManager({
    host,
    openWindow: vi.fn(() => fakeWindow()),
    createWindowId: () => windowId,
    createChannel: () => undefined,
    pollIntervalMs: 60_000,
  });
}

/**
 * Wires one main window to two child pop-outs: children forward their sends
 * into the main host's subscription stream and the main host routes sends to
 * each registered child, matching the real `WindowBridgeHost` topology.
 */
function wireSiblingWindows(): {
  readonly main: PopoutManager;
  readonly alphaHost: FakeHost;
  readonly betaHost: FakeHost;
  readonly mainHost: FakeHost;
} {
  const mainHost = makeHost("workspace-1", "window-main");
  const alphaHost = makeHost("workspace-1", "window-alpha");
  const betaHost = makeHost("workspace-1", "window-beta");
  alphaHost.send = (_target, message) => {
    mainHost.emit("window-alpha", message);
    return true;
  };
  betaHost.send = (_target, message) => {
    mainHost.emit("window-beta", message);
    return true;
  };
  mainHost.send = (target, message) => {
    if (target === "window-alpha") {
      alphaHost.emit("window-alpha", message);
      return true;
    }
    if (target === "window-beta") {
      betaHost.emit("window-beta", message);
      return true;
    }
    return false;
  };
  const ids = ["window-alpha", "window-beta"];
  let index = 0;
  const main = new PopoutManager({
    host: mainHost,
    openWindow: vi.fn(() => fakeWindow()) as unknown as (
      path: string,
      target: string,
      features: string,
    ) => Window | null,
    createWindowId: () => ids[index++] ?? "window-x",
    createChannel: () => undefined,
    pollIntervalMs: 60_000,
  });
  return { main, alphaHost, betaHost, mainHost };
}

describe("PopoutManager", () => {
  it("opens a clean pop-out URL and mounts the panel after bridge init", () => {
    const openWindow = vi.fn(() => fakeWindow());
    const host = makeHost();
    const manager = new PopoutManager({
      host,
      openWindow,
      createWindowId: () => "popout-1",
      createChannel: () => undefined,
      pollIntervalMs: 60_000,
    });
    const changes = panel("changes", "changes");
    const { api, removed } = makeApi([changes]);
    manager.attachHostApi(api);

    const opened = manager.popoutPanel(api, changes.id);
    expect(opened).not.toBeNull();
    expect(openWindow).toHaveBeenCalledWith(
      "/window/popout-1",
      "soramux-popout-1",
      "popup,width=960,height=680",
    );
    const openedPath = String((openWindow.mock.calls[0] as unknown[] | undefined)?.[0] ?? "");
    expect(openedPath).not.toContain("#token=");
    expect(removed).toEqual([changes.id]);
    expect(host.sent).toHaveLength(0);

    manager.mountTrackedPanels("popout-1");
    expect(host.sent[0]).toMatchObject({
      windowId: "popout-1",
      message: {
        type: "panel:mount",
        panels: [{ kind: "changes", sessionId: "session-1", instanceId: "changes" }],
      },
    });
    manager.dispose();
  });

  it("pops out a whole group preserving every panel", () => {
    const host = makeHost();
    const manager = createManager(host, "popout-group");
    const changes = panel("changes", "changes");
    const files = panel("files", "files");
    const { api, removedGroups } = makeApi([changes, files]);
    manager.attachHostApi(api);

    manager.popoutGroup(api, "group-a");
    expect(removedGroups).toEqual(["group-a"]);
    manager.mountTrackedPanels("popout-group");
    expect(host.sent[0]?.message).toMatchObject({
      type: "panel:mount",
      panels: [
        { kind: "changes", instanceId: "changes" },
        { kind: "files", instanceId: "files" },
      ],
    });
    manager.dispose();
  });

  it("mounts tracked panels when the child reports window state", () => {
    const host = makeHost();
    const manager = createManager(host, "popout-state");
    const changes = panel("changes", "changes");
    const { api } = makeApi([changes]);
    manager.attachHostApi(api);
    manager.popoutPanel(api, changes.id);

    host.emit("popout-state", {
      type: "window:state",
      windowId: "popout-state",
      focused: true,
    });
    expect(host.sent[0]?.message).toMatchObject({ type: "panel:mount" });
    expect(manager.popoutCount).toBe(1);
    manager.dispose();
  });

  it("redocks on panel:closed without duplicating an existing panel id", () => {
    const host = makeHost();
    const manager = createManager(host, "popout-closed");
    const changes = panel("changes", "changes");
    const { api, added } = makeApi([changes]);
    manager.attachHostApi(api);
    manager.popoutPanel(api, changes.id);

    host.emit("popout-closed", {
      type: "panel:closed",
      windowId: "popout-closed",
      panelIds: [changes.id],
    });
    expect(added.map((entry) => entry.id)).toEqual([changes.id]);
    expect(added[0]?.params).toMatchObject({ kind: "changes", sessionId: "session-1" });
    expect(manager.popoutCount).toBe(0);
    manager.dispose();
  });

  it("redocks on panel:dock-back and ignores duplicate ids", () => {
    const host = makeHost();
    const manager = createManager(host, "popout-back");
    const changes = panel("changes", "changes");
    const { api, added } = makeApi([changes]);
    manager.attachHostApi(api);
    manager.popoutPanel(api, changes.id);

    host.emit("popout-back", {
      type: "panel:dock-back",
      workspaceId: "workspace-1",
      reason: "manual",
    });
    expect(added.map((entry) => entry.id)).toEqual([changes.id]);
    manager.dockBack("popout-back");
    expect(manager.popoutCount).toBe(0);
    manager.dispose();
  });

  it("redocks all tracked panels on heartbeat disconnect", () => {
    const host = makeHost();
    const manager = createManager(host, "popout-crashed");
    const changes = panel("changes", "changes");
    const files = panel("files", "files");
    const { api, added } = makeApi([changes, files]);
    manager.attachHostApi(api);
    manager.popoutGroup(api, "group-a");

    host.disconnect("popout-crashed");
    expect(added.map((entry) => entry.id)).toEqual(["changes:changes", "files:files"]);
    expect(manager.popoutCount).toBe(0);
    manager.dispose();
  });

  it("redocks a tracked window when the popup handle reports closed", () => {
    vi.useFakeTimers();
    const host = makeHost();
    const manager = createManager(host, "popout-poll");
    const changes = panel("changes", "changes");
    const { api, added } = makeApi([changes]);
    manager.attachHostApi(api);
    const opened = manager.popoutPanel(api, changes.id);
    if (opened !== null) {
      Object.defineProperty(opened, "closed", { value: true });
    }
    manager.mountTrackedPanels("popout-poll");
    vi.advanceTimersByTime(60_000);
    expect(added.map((entry) => entry.id)).toEqual([changes.id]);
    vi.useRealTimers();
    manager.dispose();
  });

  it("moves a panel between sibling pop-outs through panel:claim / panel:claim-ack", async () => {
    const { main, alphaHost, betaHost, mainHost } = wireSiblingWindows();
    const alpha = new PopoutManager({
      host: alphaHost,
      openWindow: vi.fn(() => fakeWindow()),
      createChannel: () => undefined,
      pollIntervalMs: 60_000,
    });
    const beta = new PopoutManager({
      host: betaHost,
      openWindow: vi.fn(() => fakeWindow()),
      createChannel: () => undefined,
      pollIntervalMs: 60_000,
    });
    const changes = panel("changes", "changes");
    const files = panel("files", "files");
    const mainResult = makeApi([changes, files]);
    // Each pop-out mounts the descriptor transferred from the main window, so
    // their Dockview instances contain that panel even though the local
    // manager does not own a tracked child window.
    const alphaResult = makeApi([changes]);
    const betaResult = makeApi([files]);
    main.attachHostApi(mainResult.api);
    alpha.attachHostApi(alphaResult.api);
    beta.attachHostApi(betaResult.api);

    const opened = main.popoutPanel(mainResult.api, changes.id);
    expect(opened).not.toBeNull();
    expect(main.popoutPanel(mainResult.api, files.id)).not.toBeNull();
    expect(main.popoutCount).toBe(2);

    const moving = alphaResult.current[0];
    if (moving === undefined) {
      throw new Error("expected an alpha panel");
    }
    const claim = beta.claimPanel({
      workspaceId: "workspace-1",
      sourceWindowId: "window-alpha",
      panelId: moving.id,
      params: moving.params,
    });
    await expect(claim).resolves.toBe(true);
    expect(alphaResult.removed).toEqual([moving.id]);
    expect(betaResult.current.some((entry) => entry.id === moving.id)).toBe(true);
    expect(betaResult.added.map((entry) => entry.id)).toEqual([moving.id]);
    mainHost.emit("window-beta", {
      type: "panel:closed",
      windowId: "window-beta",
      panelIds: [],
    });
    main.dispose();
    alpha.dispose();
    beta.dispose();
  });

  it("does not insert the panel when the source never acks the claim", async () => {
    const host = makeHost("workspace-1", "window-main");
    const manager = new PopoutManager({
      host,
      createChannel: () => undefined,
      claimTimeoutMs: 10,
      pollIntervalMs: 60_000,
    });
    const changes = panel("changes", "changes");
    const { api } = makeApi([]);
    manager.attachHostApi(api);
    const result = await manager.claimPanel({
      workspaceId: "workspace-1",
      sourceWindowId: "window-gone",
      panelId: changes.id,
      params: changes.params,
    });
    expect(result).toBe(false);
    expect(api.getPanel(changes.id)).toBeUndefined();
    manager.dispose();
  });

  it("retargets only panels following the active session", () => {
    const host = makeHost();
    const manager = createManager(host, "popout-session");
    const pinned = panel("changes", "pinned");
    const following = panel("transcript", "following");
    const pinnedFollowing = {
      ...pinned,
      params: {
        kind: "changes" as const,
        sessionId: "session-1",
        instanceId: "pinned",
        followActiveSession: false,
      },
    };
    const followingFollowing = {
      ...following,
      params: {
        kind: "transcript" as const,
        sessionId: "session-1",
        instanceId: "following",
        followActiveSession: true,
      },
    };
    const { api } = makeApi([pinnedFollowing, followingFollowing]);
    manager.attachHostApi(api);
    manager.popoutPanel(api, following.id);
    manager.retargetSession("session-2");
    expect(host.sent[0]?.message).toMatchObject({
      type: "panel:retarget-session",
      panelId: following.id,
      sessionId: "session-2",
      followActiveSession: true,
    });
    expect(manager.popoutCount).toBe(1);
    manager.dispose();
  });

  it("forwards panel:send-prompt from the popout to the host callback", () => {
    const received: { sessionId: string; text: string; clusterId: string }[] = [];
    const host = makeHost();
    const manager = new PopoutManager({
      host,
      createWindowId: () => "popout-prompt",
      createChannel: () => undefined,
      pollIntervalMs: 60_000,
      onPromptMessage: (message) => received.push(message),
    });
    const changes = panel("changes", "changes");
    const { api } = makeApi([changes]);
    manager.attachHostApi(api);
    manager.popoutPanel(api, changes.id);
    host.emit("popout-prompt", {
      type: "panel:send-prompt",
      sessionId: "session-1",
      text: "Run tests",
      clusterId: "local",
    });
    expect(received).toEqual([{ sessionId: "session-1", text: "Run tests", clusterId: "local" }]);
    manager.dispose();
  });

  it("ignores a claim from another workspace", async () => {
    const host = makeHost("workspace-1", "window-main");
    const manager = createManager(host, "popout-foreign");
    await expect(
      manager.claimPanel({
        workspaceId: "workspace-2",
        sourceWindowId: "window-other",
        panelId: "changes:changes",
        params: { kind: "changes", sessionId: "s", instanceId: "changes" },
      }),
    ).resolves.toBe(false);
    manager.dispose();
  });
});
