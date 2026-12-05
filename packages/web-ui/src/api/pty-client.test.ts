// SPDX-License-Identifier: AGPL-3.0-or-later

import { create, fromBinary, toBinary } from "@bufbuild/protobuf";
import {
  PtyAttachRole,
  PtyExitSchema,
  PtyKind,
  WsClientFrameSchema,
  WsServerFrameSchema,
} from "@soramux/proto-ts";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  PtyClient,
  authHandshakeFrame,
  claimControlFrame,
  decodeServerFrame,
  encodeClientFrame,
  pingFrame,
  ptyWebSocketUrl,
  resizeFrame,
  stdinFrame,
} from "./pty-client";

class FakeSocket {
  binaryType = "blob";
  readyState = 0;
  onopen: (() => void) | undefined;
  onmessage: ((message: { data: ArrayBuffer }) => void) | undefined;
  onerror: (() => void) | undefined;
  onclose: (() => void) | undefined;
  readonly sent: ArrayBuffer[] = [];
  closed = false;

  send(data: ArrayBuffer): void {
    this.sent.push(data);
  }

  open(): void {
    this.readyState = 1;
  }

  close(): void {
    this.closed = true;
    this.readyState = 3;
  }
}

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("PTY frame codecs", () => {
  it("round-trips the auth handshake with replay enabled", () => {
    const frame = encodeClientFrame(authHandshakeFrame("secret-token"));
    expect(frame).toBeInstanceOf(Uint8Array);
    expect(frame.byteLength).toBeGreaterThan(0);
    const decoded = fromBinary(WsClientFrameSchema, frame);
    expect(decoded.payload).toMatchObject({
      case: "auth",
      value: { bearerToken: "secret-token", replayScrollback: true, kind: PtyKind.TERMINAL },
    });
  });

  it("selects the requested PTY kind for agent TUIs and operator shells", () => {
    const agent = fromBinary(
      WsClientFrameSchema,
      encodeClientFrame(authHandshakeFrame("token", PtyKind.AGENT)),
    );
    const terminal = fromBinary(
      WsClientFrameSchema,
      encodeClientFrame(authHandshakeFrame("token", PtyKind.TERMINAL)),
    );
    expect(agent.payload).toMatchObject({
      case: "auth",
      value: { kind: PtyKind.AGENT },
    });
    expect(terminal.payload).toMatchObject({
      case: "auth",
      value: { kind: PtyKind.TERMINAL },
    });
  });

  it("encodes controller role, stable client id, and take-control intent", () => {
    const decoded = fromBinary(
      WsClientFrameSchema,
      encodeClientFrame(
        authHandshakeFrame("token", {
          kind: PtyKind.TERMINAL,
          role: PtyAttachRole.CONTROLLER,
          clientId: "window-main:terminal:terminal",
          takeControl: true,
        }),
      ),
    );
    expect(decoded.payload).toMatchObject({
      case: "auth",
      value: {
        role: PtyAttachRole.CONTROLLER,
        clientId: "window-main:terminal:terminal",
        takeControl: true,
      },
    });
  });

  it("defaults handshakes to controller and generates a client id when omitted", () => {
    const decoded = fromBinary(WsClientFrameSchema, encodeClientFrame(authHandshakeFrame("token")));
    expect(decoded.payload).toMatchObject({
      case: "auth",
      value: { role: PtyAttachRole.CONTROLLER, takeControl: true },
    });
    expect(decoded.payload.case).toBe("auth");
    if (decoded.payload.case === "auth") {
      expect(decoded.payload.value.clientId.length).toBeGreaterThan(0);
    }
  });

  it("encodes a claim-control frame", () => {
    const decoded = fromBinary(WsClientFrameSchema, encodeClientFrame(claimControlFrame()));
    expect(decoded.payload).toEqual({ case: "claimControl", value: true });
  });

  it("defers a claim issued before auth and sends claimControl after the ack", () => {
    const sockets: FakeSocket[] = [];
    vi.stubGlobal(
      "WebSocket",
      class {
        static readonly OPEN = 1;
        constructor() {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket;
        }
      },
    );
    const client = new PtyClient({
      sessionId: "session-1",
      clusterId: () => "local",
      clientId: "window-a:terminal",
      onOutput: () => undefined,
      onExit: () => undefined,
      onError: () => undefined,
    });
    client.start();
    const socket = sockets[0];
    expect(socket).toBeDefined();
    client.claimControl();
    socket?.open();
    socket?.onopen?.();
    expect(socket?.sent).toHaveLength(1);

    const ack = toBinary(
      WsServerFrameSchema,
      create(WsServerFrameSchema, {
        payload: {
          case: "authAck",
          value: {
            ok: true,
            message: "",
            grantedRole: PtyAttachRole.CONTROLLER,
            controllerClientId: "window-b:terminal",
          },
        },
      }),
    );
    socket?.onmessage?.({ data: ack.buffer as ArrayBuffer });
    const sent = socket?.sent.at(-1);
    expect(sent).toBeDefined();
    expect(fromBinary(WsClientFrameSchema, new Uint8Array(sent ?? [])).payload).toEqual({
      case: "claimControl",
      value: true,
    });
    client.stop();
  });

  it("sends the configured kind in the live auth handshake", () => {
    const sockets: FakeSocket[] = [];
    vi.stubGlobal(
      "WebSocket",
      class {
        static readonly OPEN = 1;
        constructor() {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket;
        }
      },
    );
    const client = new PtyClient({
      sessionId: "session-1",
      clusterId: () => "local",
      ptyKind: PtyKind.AGENT,
      onOutput: () => undefined,
      onExit: () => undefined,
      onError: () => undefined,
    });
    client.start();
    const socket = sockets[0];
    socket?.open();
    socket?.onopen?.();
    const frame = fromBinary(WsClientFrameSchema, new Uint8Array(socket?.sent[0] ?? []));
    expect(frame.payload).toMatchObject({ case: "auth", value: { kind: PtyKind.AGENT } });
    client.stop();
  });

  it("encodes stdin, resize, and ping frames", () => {
    expect(
      encodeClientFrame(stdinFrame(new TextEncoder().encode("ls\n"))).byteLength,
    ).toBeGreaterThan(0);
    expect(encodeClientFrame(resizeFrame(120, 40)).byteLength).toBeGreaterThan(0);
    expect(encodeClientFrame(pingFrame(7n)).byteLength).toBeGreaterThan(0);
  });

  it("decodes server stdout, exit, and error frames", () => {
    const exitFrame = toBinary(
      WsServerFrameSchema,
      create(WsServerFrameSchema, {
        payload: { case: "exited", value: create(PtyExitSchema, { exitCode: 130 }) },
      }),
    );
    expect(decodeServerFrame(exitFrame).payload).toMatchObject({
      case: "exited",
      value: { exitCode: 130 },
    });

    const stdout = new Uint8Array([104, 105]);
    const stdoutFrame = toBinary(
      WsServerFrameSchema,
      create(WsServerFrameSchema, { payload: { case: "stdoutData", value: stdout } }),
    );
    expect(decodeServerFrame(stdoutFrame).payload).toMatchObject({
      case: "stdoutData",
      value: stdout,
    });
  });

  it("builds the documented websocket endpoint", () => {
    const url = new URL(ptyWebSocketUrl("session-1", "local"));
    expect(url.pathname).toBe("/ws/pty");
    expect(url.searchParams.get("session_id")).toBe("session-1");
    expect(url.searchParams.get("cluster_id")).toBe("local");
    expect(url.protocol).toBe("ws:");
  });

  it("defers a resize issued before the socket opens and sends it after auth", () => {
    const sockets: FakeSocket[] = [];
    vi.stubGlobal(
      "WebSocket",
      class {
        static readonly OPEN = 1;
        constructor() {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket;
        }
      },
    );
    const client = new PtyClient({
      sessionId: "session-1",
      clusterId: () => "local",
      onOutput: () => undefined,
      onExit: () => undefined,
      onError: () => undefined,
    });
    client.start();
    const socket = sockets[0];
    expect(socket).toBeDefined();
    client.resize(120, 40);
    socket?.open();
    socket?.onopen?.();
    const ack = toBinary(
      WsServerFrameSchema,
      create(WsServerFrameSchema, {
        payload: { case: "authAck", value: { ok: true, message: "" } },
      }),
    );
    socket?.onmessage?.({ data: ack.buffer as ArrayBuffer });
    const frames = socket?.sent ?? [];
    const decoded = frames.map(
      (frame) => fromBinary(WsClientFrameSchema, new Uint8Array(frame)).payload.case,
    );
    expect(decoded).toEqual(["auth", "resize"]);
    client.stop();
  });

  it("tracks granted controller metadata and broadcasts control changes", () => {
    const sockets: FakeSocket[] = [];
    vi.stubGlobal(
      "WebSocket",
      class {
        static readonly OPEN = 1;
        constructor() {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket;
        }
      },
    );
    const changes: {
      grantedRole: PtyAttachRole;
      controllerClientId: string;
      isController: boolean;
      cols?: number;
      rows?: number;
    }[] = [];
    const client = new PtyClient({
      sessionId: "session-1",
      clusterId: () => "local",
      clientId: "window-a:terminal",
      onOutput: () => undefined,
      onExit: () => undefined,
      onError: () => undefined,
      onControlChange: (info) => changes.push(info),
    });
    client.start();
    const socket = sockets[0];
    socket?.open();
    socket?.onopen?.();

    const ack = toBinary(
      WsServerFrameSchema,
      create(WsServerFrameSchema, {
        payload: {
          case: "authAck",
          value: {
            ok: true,
            message: "",
            grantedRole: PtyAttachRole.CONTROLLER,
            controllerClientId: "window-a:terminal",
          },
        },
      }),
    );
    socket?.onmessage?.({ data: ack.buffer as ArrayBuffer });
    expect(changes[0]).toMatchObject({
      grantedRole: PtyAttachRole.CONTROLLER,
      controllerClientId: "window-a:terminal",
      isController: true,
    });

    const changed = toBinary(
      WsServerFrameSchema,
      create(WsServerFrameSchema, {
        payload: {
          case: "controlChanged",
          value: { controllerClientId: "window-b:terminal", cols: 132, rows: 41 },
        },
      }),
    );
    socket?.onmessage?.({ data: changed.buffer as ArrayBuffer });
    expect(changes[1]).toMatchObject({
      controllerClientId: "window-b:terminal",
      isController: false,
      cols: 132,
      rows: 41,
    });

    client.claimControl();
    const sent = socket?.sent.at(-1);
    expect(sent).toBeDefined();
    expect(fromBinary(WsClientFrameSchema, new Uint8Array(sent ?? [])).payload).toEqual({
      case: "claimControl",
      value: true,
    });
    client.stop();
  });

  it("ignores frames from a socket replaced by a cluster switch", () => {
    const sockets: FakeSocket[] = [];
    vi.stubGlobal(
      "WebSocket",
      class {
        static readonly OPEN = 1;
        constructor() {
          const socket = new FakeSocket();
          sockets.push(socket);
          return socket;
        }
      },
    );
    let activeCluster = "local";
    const output: number[] = [];
    const client = new PtyClient({
      sessionId: "session-1",
      clusterId: () => activeCluster,
      onOutput: (data) => output.push(data[0] ?? -1),
      onExit: () => undefined,
      onError: () => undefined,
    });
    client.start();
    const first = sockets[0];
    expect(first).toBeDefined();

    const exitFrame = toBinary(
      WsServerFrameSchema,
      create(WsServerFrameSchema, {
        payload: { case: "stdoutData", value: new Uint8Array([65]) },
      }),
    );
    first?.open();
    first?.onmessage?.({ data: exitFrame.buffer as ArrayBuffer });

    activeCluster = "peer-a";
    client.switchCluster();
    const second = sockets[1];
    expect(second).toBeDefined();
    first?.onmessage?.({ data: exitFrame.buffer as ArrayBuffer });
    expect(output).toEqual([65]);

    second?.open();
    second?.onmessage?.({ data: exitFrame.buffer as ArrayBuffer });
    expect(output).toEqual([65, 65]);
    client.stop();
  });
});
