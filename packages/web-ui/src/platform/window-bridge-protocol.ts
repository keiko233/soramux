// SPDX-License-Identifier: AGPL-3.0-or-later

const WINDOW_BRIDGE_HANDSHAKE = "soramux:bridge-handshake";

export type WindowBridgeChildKind = "iframe" | "popout";

type WindowBridgePanelKind = "transcript" | "changes" | "context" | "files" | "terminal" | "iframe";

/**
 * Serializable panel identity carried across windows before the dock feature
 * slice lands. The shape is intentionally structural so future dock descriptors
 * can be sent verbatim without a platform dependency on `features/dock`.
 */
interface DockPanelDescriptor {
  readonly kind: WindowBridgePanelKind;
  readonly sessionId: string;
  readonly instanceId: string;
  readonly followActiveSession?: boolean;
  readonly iframeUrl?: string;
  readonly title?: string;
}

type WindowBridgePanelMessage =
  | {
      readonly type: "panel:mount";
      readonly panels: readonly DockPanelDescriptor[];
      readonly layout?: string;
    }
  | {
      readonly type: "panel:retarget-session";
      readonly panelId: string;
      readonly sessionId: string;
      readonly followActiveSession: boolean;
    }
  | {
      readonly type: "panel:send-prompt";
      readonly sessionId: string;
      readonly text: string;
      readonly clusterId: string;
    }
  | {
      readonly type: "panel:claim";
      readonly workspaceId: string;
      readonly sourceWindowId: string;
      readonly panelId: string;
      readonly targetWindowId: string;
      readonly descriptor: DockPanelDescriptor;
    }
  | {
      readonly type: "panel:claim-ack";
      readonly workspaceId: string;
      readonly panelId: string;
      readonly targetWindowId: string;
      readonly accepted: boolean;
      readonly reason?: string;
    }
  | {
      readonly type: "panel:dock-back";
      readonly workspaceId: string;
      readonly reason: "manual" | "closed" | "crashed";
    }
  | {
      readonly type: "panel:closed";
      readonly windowId: string;
      readonly panelIds: readonly string[];
    };

type WindowBridgeWindowMessage =
  | {
      readonly type: "window:focus";
      readonly windowId: string;
    }
  | {
      readonly type: "window:close";
      readonly windowId: string;
    }
  | {
      readonly type: "window:state";
      readonly windowId: string;
      readonly focused: boolean;
    };

type WindowBridgeAuthMessage = {
  readonly type: "auth:token-updated";
  readonly token: string;
};

type WindowBridgeControlMessage =
  | {
      readonly type: "bridge:ping";
      readonly nonce: number;
    }
  | {
      readonly type: "bridge:pong";
      readonly nonce: number;
    }
  | {
      readonly type: "bridge:error";
      readonly code: string;
      readonly message: string;
    };

export type WindowBridgeMessage =
  | WindowBridgePanelMessage
  | WindowBridgeWindowMessage
  | WindowBridgeAuthMessage
  | WindowBridgeControlMessage;

interface WindowBridgeHello {
  readonly tag: typeof WINDOW_BRIDGE_HANDSHAKE;
  readonly type: "bridge:hello";
  readonly windowId: string;
  readonly kind: WindowBridgeChildKind;
}

export interface WindowBridgeInit {
  readonly tag: typeof WINDOW_BRIDGE_HANDSHAKE;
  readonly type: "bridge:init";
  readonly workspaceId: string;
  readonly hostWindowId: string;
  readonly windowId: string;
  readonly clusterId: string;
  readonly locale: string;
  readonly authToken?: string;
  readonly initialPayload?: WindowBridgePanelMessage;
}

interface WindowBridgeInitialContent {
  readonly panels: readonly DockPanelDescriptor[];
  readonly layout?: string;
}

export interface WindowBridgeHostConfig {
  readonly workspaceId: string;
  readonly windowId: string;
  readonly clusterId: string;
  readonly locale: string;
  readonly readAuthToken?: () => string | undefined;
  readonly initialPayloadFor?: (windowId: string) => WindowBridgeInitialContent | undefined;
  readonly pollIntervalMs?: number;
  readonly heartbeatIntervalMs?: number;
}

export interface WindowBridgeChildTarget {
  readonly kind: WindowBridgeChildKind;
  readonly window: Window;
}

export interface WindowBridgeChildRuntime {
  readonly windowId: string;
  readonly kind: WindowBridgeChildKind;
  readonly send: (message: WindowBridgeMessage) => void;
  readonly close: () => void;
  readonly isClosed: () => boolean;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

export function isWindowBridgeHello(value: unknown): value is WindowBridgeHello {
  if (!isRecord(value)) {
    return false;
  }
  return (
    value["tag"] === WINDOW_BRIDGE_HANDSHAKE &&
    value["type"] === "bridge:hello" &&
    typeof value["windowId"] === "string" &&
    value["windowId"].length > 0 &&
    (value["kind"] === "iframe" || value["kind"] === "popout")
  );
}

export function isWindowBridgeInit(value: unknown): value is WindowBridgeInit {
  if (!isRecord(value)) {
    return false;
  }
  return (
    value["tag"] === WINDOW_BRIDGE_HANDSHAKE &&
    value["type"] === "bridge:init" &&
    typeof value["workspaceId"] === "string" &&
    value["workspaceId"].length > 0 &&
    typeof value["hostWindowId"] === "string" &&
    value["hostWindowId"].length > 0 &&
    typeof value["windowId"] === "string" &&
    value["windowId"].length > 0 &&
    typeof value["clusterId"] === "string" &&
    value["clusterId"].length > 0 &&
    typeof value["locale"] === "string" &&
    (value["authToken"] === undefined || typeof value["authToken"] === "string")
  );
}

function isPanelMessage(value: unknown): value is WindowBridgePanelMessage {
  if (!isRecord(value) || typeof value["type"] !== "string") {
    return false;
  }
  switch (value["type"]) {
    case "panel:mount":
      return isPanelDescriptorArray(value["panels"]);
    case "panel:retarget-session":
      return (
        typeof value["panelId"] === "string" &&
        typeof value["sessionId"] === "string" &&
        typeof value["followActiveSession"] === "boolean"
      );
    case "panel:send-prompt":
      return (
        typeof value["sessionId"] === "string" &&
        value["sessionId"].length > 0 &&
        typeof value["text"] === "string" &&
        value["text"].length > 0 &&
        typeof value["clusterId"] === "string" &&
        value["clusterId"].length > 0
      );
    case "panel:claim":
      return (
        typeof value["workspaceId"] === "string" &&
        typeof value["sourceWindowId"] === "string" &&
        typeof value["panelId"] === "string" &&
        typeof value["targetWindowId"] === "string" &&
        isPanelDescriptor(value["descriptor"])
      );
    case "panel:claim-ack":
      return (
        typeof value["workspaceId"] === "string" &&
        typeof value["panelId"] === "string" &&
        typeof value["targetWindowId"] === "string" &&
        typeof value["accepted"] === "boolean" &&
        (value["reason"] === undefined || typeof value["reason"] === "string")
      );
    case "panel:dock-back":
      return (
        typeof value["workspaceId"] === "string" &&
        (value["reason"] === "manual" ||
          value["reason"] === "closed" ||
          value["reason"] === "crashed")
      );
    case "panel:closed":
      return (
        typeof value["windowId"] === "string" &&
        Array.isArray(value["panelIds"]) &&
        value["panelIds"].every((item) => typeof item === "string")
      );
    default:
      return false;
  }
}

function isWindowMessage(value: unknown): value is WindowBridgeWindowMessage {
  if (!isRecord(value) || typeof value["type"] !== "string") {
    return false;
  }
  switch (value["type"]) {
    case "window:focus":
    case "window:close":
      return typeof value["windowId"] === "string" && value["windowId"].length > 0;
    case "window:state":
      return (
        typeof value["windowId"] === "string" &&
        value["windowId"].length > 0 &&
        typeof value["focused"] === "boolean"
      );
    default:
      return false;
  }
}

function isAuthMessage(value: unknown): value is WindowBridgeAuthMessage {
  return (
    isRecord(value) &&
    value["type"] === "auth:token-updated" &&
    typeof value["token"] === "string" &&
    value["token"].length > 0
  );
}

function isControlMessage(value: unknown): value is WindowBridgeControlMessage {
  if (!isRecord(value) || typeof value["type"] !== "string") {
    return false;
  }
  switch (value["type"]) {
    case "bridge:ping":
    case "bridge:pong":
      return typeof value["nonce"] === "number";
    case "bridge:error":
      return typeof value["code"] === "string" && typeof value["message"] === "string";
    default:
      return false;
  }
}

export function isWindowBridgeMessage(value: unknown): value is WindowBridgeMessage {
  return (
    isPanelMessage(value) ||
    isWindowMessage(value) ||
    isAuthMessage(value) ||
    isControlMessage(value)
  );
}

function isPanelDescriptor(value: unknown): value is DockPanelDescriptor {
  if (!isRecord(value)) {
    return false;
  }
  return (
    (value["kind"] === "transcript" ||
      value["kind"] === "changes" ||
      value["kind"] === "context" ||
      value["kind"] === "files" ||
      value["kind"] === "terminal" ||
      value["kind"] === "iframe") &&
    typeof value["sessionId"] === "string" &&
    typeof value["instanceId"] === "string" &&
    (value["followActiveSession"] === undefined ||
      typeof value["followActiveSession"] === "boolean") &&
    (value["iframeUrl"] === undefined || typeof value["iframeUrl"] === "string") &&
    (value["title"] === undefined || typeof value["title"] === "string")
  );
}

function isPanelDescriptorArray(value: unknown): value is readonly DockPanelDescriptor[] {
  return Array.isArray(value) && value.every(isPanelDescriptor);
}

export function createWindowBridgeInit(
  config: WindowBridgeHostConfig,
  windowId: string,
  token: string | undefined,
): WindowBridgeInit {
  const initial = config.initialPayloadFor?.(windowId);
  return {
    tag: WINDOW_BRIDGE_HANDSHAKE,
    type: "bridge:init",
    workspaceId: config.workspaceId,
    hostWindowId: config.windowId,
    windowId,
    clusterId: config.clusterId,
    locale: config.locale,
    ...(token === undefined || token.length === 0 ? {} : { authToken: token }),
    ...(initial === undefined
      ? {}
      : {
          initialPayload: {
            type: "panel:mount",
            panels: initial.panels,
            ...(initial.layout === undefined ? {} : { layout: initial.layout }),
          },
        }),
  };
}
