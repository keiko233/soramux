// SPDX-License-Identifier: AGPL-3.0-or-later

import { create, fromBinary, toBinary } from "@bufbuild/protobuf";
import {
  AuthHandshakeSchema,
  PtyAttachRole,
  PtyResizeSchema,
  PtyKind,
  WsClientFrameSchema,
  WsServerFrameSchema,
  type WsClientFrame,
  type WsServerFrame,
} from "@soramux/proto-ts";
import { backoffDelay } from "./backoff";
import { LOCAL_CLUSTER_ID, normalizeClusterId } from "./cluster-selection";
import { readBearerToken } from "./transport";
import { m } from "../paraglide/messages.js";

export interface PtyClientOptions {
  readonly sessionId: string;
  readonly clusterId: () => string;
  /** Defaults to `PTY_KIND_TERMINAL` (operator shell), including on ACP sessions. */
  readonly ptyKind?: PtyKind;
  /** Defaults to `PTY_ATTACH_ROLE_CONTROLLER`. */
  readonly role?: PtyAttachRole;
  /** Stable per-window/panel id. A random id is generated when omitted. */
  readonly clientId?: string;
  /** Controllers claim resize control on attach. Defaults to true. */
  readonly takeControl?: boolean;
  readonly onControlChange?: (info: PtyControlInfo) => void;
  readonly onOutput: (data: Uint8Array) => void;
  readonly onExit: (exitCode: number) => void;
  readonly onError: (message: string) => void;
  readonly onStatusChange?: (status: "connecting" | "connected" | "closed") => void;
}

export interface PtyControlInfo {
  readonly grantedRole: PtyAttachRole;
  readonly controllerClientId: string;
  readonly isController: boolean;
  readonly cols?: number;
  readonly rows?: number;
}

export interface PtyAuthHandshakeOptions {
  readonly kind?: PtyKind;
  readonly role?: PtyAttachRole;
  readonly clientId?: string;
  readonly takeControl?: boolean;
}

export function encodeClientFrame(frame: WsClientFrame): Uint8Array {
  return toBinary(WsClientFrameSchema, frame);
}

export function decodeServerFrame(data: ArrayBuffer | Uint8Array): WsServerFrame {
  return fromBinary(WsServerFrameSchema, data instanceof Uint8Array ? data : new Uint8Array(data));
}

export function authHandshakeFrame(
  bearerToken: string,
  kindOrOptions: PtyKind | PtyAuthHandshakeOptions = PtyKind.TERMINAL,
): WsClientFrame {
  const options = typeof kindOrOptions === "number" ? { kind: kindOrOptions } : kindOrOptions;
  const role = options.role ?? PtyAttachRole.CONTROLLER;
  return create(WsClientFrameSchema, {
    payload: {
      case: "auth",
      value: create(AuthHandshakeSchema, {
        bearerToken,
        replayScrollback: true,
        kind: options.kind ?? PtyKind.TERMINAL,
        role,
        clientId: options.clientId ?? createClientId(),
        takeControl: options.takeControl ?? role === PtyAttachRole.CONTROLLER,
      }),
    },
  });
}

export function claimControlFrame(): WsClientFrame {
  return create(WsClientFrameSchema, { payload: { case: "claimControl", value: true } });
}

export function stdinFrame(data: Uint8Array): WsClientFrame {
  return create(WsClientFrameSchema, { payload: { case: "stdinData", value: data } });
}

export function resizeFrame(cols: number, rows: number): WsClientFrame {
  return create(WsClientFrameSchema, {
    payload: { case: "resize", value: create(PtyResizeSchema, { cols, rows }) },
  });
}

export function pingFrame(nonce: bigint): WsClientFrame {
  return create(WsClientFrameSchema, { payload: { case: "pingNonce", value: nonce } });
}

export function ptyWebSocketUrl(sessionId: string, clusterId: string): string {
  const origin = globalThis.location?.origin ?? "http://127.0.0.1:0";
  const url = new URL("/ws/pty", origin);
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
  url.searchParams.set("session_id", sessionId);
  url.searchParams.set("cluster_id", normalizeClusterId(clusterId));
  return url.toString();
}

/**
 * A session id is only unique within its owning cluster. Locally listed
 * sessions inherit the active cluster so `/ws/pty` is routed to the same peer
 * that supplied the session.
 */
export function sessionClusterId(ownerClusterId: string, activeClusterId: string): string {
  const normalized = normalizeClusterId(ownerClusterId);
  return normalized === LOCAL_CLUSTER_ID ? normalizeClusterId(activeClusterId) : normalized;
}

const HEARTBEAT_MS = 15_000;
const MAX_MISSED_PONGS = 2;

export function createClientId(prefix = "pty"): string {
  if (typeof globalThis.crypto?.randomUUID === "function") {
    return `${prefix}-${globalThis.crypto.randomUUID()}`;
  }
  return `${prefix}-${Math.random().toString(36).slice(2)}`;
}

function toArrayBuffer(data: Uint8Array): ArrayBuffer {
  const copy = new ArrayBuffer(data.byteLength);
  new Uint8Array(copy).set(data);
  return copy;
}

/**
 * Binary protobuf WebSocket client for `GET /ws/pty`. The socket is only ever
 * created here; UI code receives decoded output/exit callbacks.
 */
export class PtyClient {
  readonly #options: PtyClientOptions;
  readonly #clientId: string;
  readonly #role: PtyAttachRole;
  #socket: WebSocket | undefined;
  #heartbeat: ReturnType<typeof setInterval> | undefined;
  #reconnect: ReturnType<typeof setTimeout> | undefined;
  #nonce = 1n;
  #missedPongs = 0;
  #attempt = 0;
  #stopped = false;
  #exited = false;
  #pendingResize: { cols: number; rows: number } | undefined;
  #lastResize: { cols: number; rows: number } | undefined;
  #grantedRole: PtyAttachRole;
  #controllerClientId = "";
  #isController = false;
  #pendingClaim = false;
  #authenticated = false;

  constructor(options: PtyClientOptions) {
    this.#options = options;
    this.#clientId = options.clientId ?? createClientId();
    this.#role = options.role ?? PtyAttachRole.CONTROLLER;
    this.#grantedRole = this.#role;
  }

  start(): void {
    this.#stopped = false;
    this.#exited = false;
    this.#connect();
  }

  /**
   * Cluster selection is read at socket-open time rather than replayed blindly:
   * a remote cluster must never inherit a local PTY URL.
   */
  switchCluster(): void {
    if (this.#stopped || this.#exited) {
      return;
    }
    this.#attempt = 0;
    this.#clearTimers();
    const previous = this.#socket;
    this.#socket = undefined;
    previous?.close(1000, "cluster switched");
    this.#connect();
  }

  stop(): void {
    this.#stopped = true;
    this.#clearTimers();
    const socket = this.#socket;
    this.#socket = undefined;
    socket?.close(1000, "client closed");
  }

  sendStdin(data: string | Uint8Array): void {
    const bytes = typeof data === "string" ? new TextEncoder().encode(data) : data;
    this.#send(stdinFrame(bytes));
  }

  resize(cols: number, rows: number): void {
    if (cols <= 0 || rows <= 0) {
      return;
    }
    this.#lastResize = { cols, rows };
    if (this.#socket?.readyState !== WebSocket.OPEN) {
      this.#pendingResize = { cols, rows };
      return;
    }
    this.#pendingResize = undefined;
    this.#send(resizeFrame(cols, rows));
  }

  /** Promotes this controller to the active resize controller without reconnecting. */
  claimControl(): void {
    if (this.#role !== PtyAttachRole.CONTROLLER) {
      return;
    }
    if (!this.#authenticated || this.#socket?.readyState !== WebSocket.OPEN) {
      this.#pendingClaim = true;
      return;
    }
    this.#pendingClaim = false;
    this.#send(claimControlFrame());
  }

  #connect(): void {
    if (this.#stopped) {
      return;
    }
    this.#options.onStatusChange?.("connecting");
    const clusterId = normalizeClusterId(this.#options.clusterId());
    const socket = new WebSocket(ptyWebSocketUrl(this.#options.sessionId, clusterId));
    socket.binaryType = "arraybuffer";
    this.#socket = socket;
    this.#authenticated = false;

    socket.onopen = () => {
      if (socket !== this.#socket) {
        return;
      }
      socket.send(
        toArrayBuffer(
          encodeClientFrame(
            authHandshakeFrame(readBearerToken() ?? "", {
              kind: this.#options.ptyKind ?? PtyKind.TERMINAL,
              role: this.#role,
              clientId: this.#clientId,
              takeControl: this.#options.takeControl ?? this.#role === PtyAttachRole.CONTROLLER,
            }),
          ),
        ),
      );
    };

    socket.onmessage = (message) => {
      if (socket !== this.#socket) {
        return;
      }
      if (!(message.data instanceof ArrayBuffer)) {
        this.#options.onError(m.terminal_error_non_binary_frame());
        socket.close(1003, "binary frames required");
        return;
      }
      this.#handleFrame(socket, decodeServerFrame(message.data));
    };

    socket.onerror = () => {
      if (socket !== this.#socket) {
        return;
      }
      this.#options.onError(m.terminal_error_connection_failed());
    };

    socket.onclose = () => {
      if (socket !== this.#socket) {
        return;
      }
      this.#authenticated = false;
      this.#clearHeartbeat();
      this.#options.onStatusChange?.("closed");
      if (this.#stopped || this.#exited) {
        return;
      }
      this.#reconnect = setTimeout(() => {
        this.#reconnect = undefined;
        this.#connect();
      }, backoffDelay(this.#attempt));
      this.#attempt += 1;
    };
  }

  #handleFrame(socket: WebSocket, frame: WsServerFrame): void {
    switch (frame.payload.case) {
      case "authAck":
        if (!frame.payload.value.ok) {
          this.#options.onError(frame.payload.value.message || m.terminal_error_auth_failed());
          this.#stopped = true;
          socket.close(1008, "auth failed");
          return;
        }
        this.#attempt = 0;
        this.#authenticated = true;
        this.#grantedRole = frame.payload.value.grantedRole;
        this.#controllerClientId = frame.payload.value.controllerClientId;
        this.#isController =
          this.#role === PtyAttachRole.CONTROLLER &&
          (this.#grantedRole === PtyAttachRole.CONTROLLER ||
            this.#grantedRole === PtyAttachRole.UNSPECIFIED) &&
          (this.#controllerClientId.length === 0 || this.#controllerClientId === this.#clientId);
        this.#emitControlChange();
        this.#options.onStatusChange?.("connected");
        this.#startHeartbeat(socket);
        if (this.#pendingClaim) {
          this.#pendingClaim = false;
          if (this.#role === PtyAttachRole.CONTROLLER) {
            this.#send(claimControlFrame());
            this.#isController = true;
            this.#controllerClientId = this.#clientId;
            this.#emitControlChange();
          }
        }
        const pendingResize = this.#pendingResize ?? this.#lastResize;
        if (pendingResize !== undefined) {
          this.#pendingResize = undefined;
          this.#send(resizeFrame(pendingResize.cols, pendingResize.rows));
        }
        break;
      case "controlChanged": {
        const change = frame.payload.value;
        this.#controllerClientId = change.controllerClientId;
        this.#isController =
          this.#role === PtyAttachRole.CONTROLLER && change.controllerClientId === this.#clientId;
        this.#emitControlChange(change.cols, change.rows);
        break;
      }
      case "stdoutData":
        this.#options.onOutput(frame.payload.value);
        break;
      case "pongNonce":
        this.#missedPongs = 0;
        break;
      case "exited":
        this.#exited = true;
        this.#clearHeartbeat();
        this.#options.onExit(frame.payload.value.exitCode);
        break;
      case "error":
        this.#options.onError(frame.payload.value);
        break;
      default:
        break;
    }
  }

  #startHeartbeat(socket: WebSocket): void {
    this.#clearHeartbeat();
    this.#missedPongs = 0;
    this.#heartbeat = setInterval(() => {
      if (this.#missedPongs >= MAX_MISSED_PONGS) {
        socket.close(1001, "heartbeat timeout");
        return;
      }
      this.#missedPongs += 1;
      this.#send(pingFrame(this.#nonce));
      this.#nonce += 1n;
    }, HEARTBEAT_MS);
  }

  #send(frame: WsClientFrame): void {
    if (this.#socket?.readyState === WebSocket.OPEN) {
      this.#socket.send(toArrayBuffer(encodeClientFrame(frame)));
    }
  }

  #emitControlChange(cols?: number, rows?: number): void {
    this.#options.onControlChange?.({
      grantedRole: this.#grantedRole,
      controllerClientId: this.#controllerClientId,
      isController: this.#isController,
      ...(cols === undefined ? {} : { cols }),
      ...(rows === undefined ? {} : { rows }),
    });
  }

  #clearHeartbeat(): void {
    if (this.#heartbeat !== undefined) {
      clearInterval(this.#heartbeat);
      this.#heartbeat = undefined;
    }
  }

  #clearTimers(): void {
    this.#clearHeartbeat();
    if (this.#reconnect !== undefined) {
      clearTimeout(this.#reconnect);
      this.#reconnect = undefined;
    }
  }
}
