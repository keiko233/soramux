// SPDX-License-Identifier: AGPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  createWindowBridgeInit,
  isWindowBridgeHello,
  isWindowBridgeInit,
  isWindowBridgeMessage,
  type WindowBridgeHostConfig,
} from "./window-bridge-protocol";
import {
  resetWindowBridgeClientForTest,
  resetWindowBridgeForTest,
  WindowBridgeClient,
  WindowBridgeHost,
} from "./window-bridge";

const ORIGIN = "http://127.0.0.1:17443";

class MockMessagePort {
  onmessage: ((event: { data: unknown }) => void) | null = null;
  peer: MockMessagePort | undefined;
  readonly posted: unknown[] = [];
  closed = false;

  postMessage(message: unknown): void {
    this.posted.push(message);
    this.peer?.onmessage?.({ data: message });
  }

  start(): void {}

  close(): void {
    this.closed = true;
  }
}

class MockMessageChannel {
  readonly port1 = new MockMessagePort();
  readonly port2 = new MockMessagePort();

  constructor() {
    this.port1.peer = this.port2;
    this.port2.peer = this.port1;
  }
}

class MockWindow {
  closed = false;
  readonly posted: { message: unknown; targetOrigin: string; transfer?: unknown[] }[] = [];
  focusCount = 0;
  closeCount = 0;
  #listener: ((event: MessageEvent<unknown>) => void) | null = null;

  postMessage(message: unknown, targetOrigin: string, transfer?: Transferable[]): void {
    this.posted.push({ message, targetOrigin, ...(transfer === undefined ? {} : { transfer }) });
  }

  addEventListener(type: string, listener: (event: MessageEvent<unknown>) => void): void {
    if (type === "message") {
      this.#listener = listener;
    }
  }

  removeEventListener(_type: string, _listener: (event: MessageEvent<unknown>) => void): void {
    this.#listener = null;
  }

  dispatch(event: MessageEvent<unknown>): void {
    this.#listener?.(event);
  }

  focus(): void {
    this.focusCount += 1;
  }

  close(): void {
    this.closeCount += 1;
    this.closed = true;
  }
}

function hostConfig(overrides: Partial<WindowBridgeHostConfig> = {}): WindowBridgeHostConfig {
  return {
    workspaceId: "workspace-1",
    windowId: "host-1",
    clusterId: "local",
    locale: "en",
    readAuthToken: () => "secret-token",
    initialPayloadFor: () => ({
      panels: [
        {
          kind: "transcript",
          sessionId: "session-1",
          instanceId: "panel-1",
        },
      ],
    }),
    ...overrides,
  };
}

beforeEach(() => {
  vi.stubGlobal("location", { origin: ORIGIN });
  vi.stubGlobal("window", {
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
  });
  vi.stubGlobal("MessageChannel", MockMessageChannel);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("WindowBridge protocol", () => {
  it("validates hello/init envelopes and rejects malformed handshakes", () => {
    expect(
      isWindowBridgeHello({
        tag: "soramux:bridge-handshake",
        type: "bridge:hello",
        windowId: "child-1",
        kind: "popout",
      }),
    ).toBe(true);
    expect(
      isWindowBridgeHello({
        tag: "soramux:bridge-handshake",
        type: "bridge:hello",
        windowId: "",
        kind: "popout",
      }),
    ).toBe(false);

    const init = createWindowBridgeInit(hostConfig(), "child-1", "secret-token");
    expect(isWindowBridgeInit(init)).toBe(true);
    expect(init.initialPayload?.type).toBe("panel:mount");
    expect(isWindowBridgeInit({ ...init, workspaceId: "" })).toBe(false);
  });

  it("recognizes typed panel and window messages", () => {
    expect(
      isWindowBridgeMessage({
        type: "panel:send-prompt",
        sessionId: "s1",
        text: "hello",
        clusterId: "local",
      }),
    ).toBe(true);
    expect(isWindowBridgeMessage({ type: "panel:send-prompt", sessionId: "", text: "x" })).toBe(
      false,
    );
    expect(isWindowBridgeMessage({ type: "window:focus", windowId: "win-1" })).toBe(true);
    expect(isWindowBridgeMessage({ type: "window:close", windowId: "" })).toBe(false);
  });
});

describe("WindowBridgeHost", () => {
  it("accepts only matching origin/source and transfers a port with auth token", async () => {
    const hostWindow = new MockWindow();
    vi.stubGlobal("window", mockGlobalWindow(hostWindow));
    const host = new WindowBridgeHost(hostConfig());
    const childWindow = new MockWindow();
    host.registerChildWithId(childWindow as unknown as Window, "popout", "popout-1");

    dispatchHostMessage(hostWindow, {
      data: {
        tag: "soramux:bridge-handshake",
        type: "bridge:hello",
        windowId: "child-1",
        kind: "popout",
      },
      origin: "http://evil.example",
      source: childWindow,
    });
    expect(childWindow.posted).toHaveLength(0);

    dispatchHostMessage(hostWindow, {
      data: {
        tag: "soramux:bridge-handshake",
        type: "bridge:hello",
        windowId: "child-1",
        kind: "popout",
      },
      origin: ORIGIN,
      source: childWindow,
    });
    expect(childWindow.posted).toHaveLength(1);
    const init = childWindow.posted[0]?.message;
    expect(isWindowBridgeInit(init)).toBe(true);
    if (isWindowBridgeInit(init)) {
      expect(init.windowId).toBe("popout-1");
    }
    expect(host.getChild("popout-1")?.kind).toBe("popout");
    host.dispose();
  });

  it("ignores hello from an unregistered or mismatched source", () => {
    const hostWindow = new MockWindow();
    vi.stubGlobal("window", mockGlobalWindow(hostWindow));
    const host = new WindowBridgeHost(hostConfig());
    const registered = new MockWindow();
    const attacker = new MockWindow();
    host.registerChild(registered as unknown as Window, "iframe");

    dispatchHostMessage(hostWindow, {
      data: {
        tag: "soramux:bridge-handshake",
        type: "bridge:hello",
        windowId: "child-1",
        kind: "iframe",
      },
      origin: ORIGIN,
      source: attacker,
    });
    expect(attacker.posted).toHaveLength(0);
    expect(host.getChild("child-1")).toBeUndefined();
    host.dispose();
  });
});

describe("WindowBridgeClient", () => {
  it("discovers opener pop-outs, adopts the transferred port, and stores the token", async () => {
    const opener = new MockWindow();
    const child = new MockWindow();
    vi.stubGlobal("window", {
      ...mockGlobalWindow(child),
      parent: child,
      opener,
    });
    const client = new WindowBridgeClient({
      windowId: "child-1",
      kind: "popout",
    });
    const port = new MockMessagePort();
    const init = createWindowBridgeInit(hostConfig(), "child-1", "secret-token");
    child.dispatch({
      data: init,
      origin: ORIGIN,
      source: opener,
      ports: [port],
    } as unknown as MessageEvent<unknown>);
    expect(client.connected).toBe(true);
    expect(client.workspaceId).toBe("workspace-1");
    expect(port.onmessage).not.toBeNull();
    client.close();
    resetWindowBridgeClientForTest();
    resetWindowBridgeForTest();
  });

  it("notifies token listeners when a host hands off a refreshed bearer token", () => {
    const opener = new MockWindow();
    const child = new MockWindow();
    vi.stubGlobal("window", {
      ...mockGlobalWindow(child),
      parent: child,
      opener,
    });
    const client = new WindowBridgeClient({
      windowId: "child-1",
      kind: "popout",
    });
    const tokens: string[] = [];
    client.onAuthToken((token) => {
      tokens.push(token);
    });
    const port = new MockMessagePort();
    child.dispatch({
      data: createWindowBridgeInit(hostConfig(), "child-1", "secret-token"),
      origin: ORIGIN,
      source: opener,
      ports: [port],
    } as unknown as MessageEvent<unknown>);
    expect(tokens).toEqual(["secret-token"]);
    port.onmessage?.({ data: { type: "auth:token-updated", token: "refresh-token" } });
    expect(tokens).toEqual(["secret-token", "refresh-token"]);
    client.close();
  });

  it("ignores init from the wrong origin or source", () => {
    const opener = new MockWindow();
    const child = new MockWindow();
    vi.stubGlobal("window", {
      ...mockGlobalWindow(child),
      parent: child,
      opener,
    });
    const client = new WindowBridgeClient({
      windowId: "child-1",
      kind: "popout",
    });
    const port = new MockMessagePort();
    child.dispatch({
      data: createWindowBridgeInit(hostConfig(), "child-1", "secret-token"),
      origin: "http://evil.example",
      source: opener,
      ports: [port],
    } as unknown as MessageEvent<unknown>);
    child.dispatch({
      data: createWindowBridgeInit(hostConfig(), "child-1", "secret-token"),
      origin: ORIGIN,
      source: new MockWindow(),
      ports: [port],
    } as unknown as MessageEvent<unknown>);
    expect(client.connected).toBe(false);
    client.close();
  });
});

function mockGlobalWindow(target: MockWindow) {
  return {
    addEventListener: (type: string, listener: (event: MessageEvent<unknown>) => void) =>
      target.addEventListener(type, listener),
    removeEventListener: (type: string, listener: (event: MessageEvent<unknown>) => void) =>
      target.removeEventListener(type, listener),
    parent: target,
    opener: null,
    close: () => target.close(),
    focus: () => target.focus(),
  };
}

function dispatchHostMessage(
  hostWindow: MockWindow,
  init: {
    readonly data: unknown;
    readonly origin: string;
    readonly source: MockWindow;
  },
): void {
  hostWindow.dispatch({ ...init, ports: [] } as unknown as MessageEvent<unknown>);
}
