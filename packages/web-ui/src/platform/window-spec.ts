// SPDX-License-Identifier: AGPL-3.0-or-later

import { appendTokenHash } from "../api/transport";
import { m } from "../paraglide/messages.js";

export type WindowKind = "main" | "settings" | "inspector" | "popout";

type WindowPresentation = "standalone" | "dialog" | "pane";

export type SettingsPath =
  | "/settings"
  | "/settings/peers"
  | "/settings/agents"
  | "/settings/accounts"
  | "/settings/accounts/new"
  | "/settings/worktrees";

export type InspectorTab = "changes" | "context" | "terminal" | "files";

export const DEFAULT_INSPECTOR_TAB: InspectorTab = "changes";

export type InspectorPath = `/inspector/${string}/${InspectorTab}`;

export type WindowPath = SettingsPath | InspectorPath;

export type PopoutWindowPath = `/window/${string}`;

export interface OpenWindowRequest {
  readonly kind: "settings";
  readonly path?: SettingsPath;
  readonly title?: string;
}

export interface WindowDescriptor {
  readonly kind: WindowKind;
  readonly presentation: WindowPresentation;
  readonly defaultPath: string;
  readonly title: string;
  readonly description: string;
}

export const WINDOW_DESCRIPTORS: Record<WindowKind, WindowDescriptor> = {
  main: {
    kind: "main",
    presentation: "standalone",
    defaultPath: "/",
    get title() {
      return m.window_title_main();
    },
    get description() {
      return m.window_description_main();
    },
  },
  settings: {
    kind: "settings",
    presentation: "dialog",
    defaultPath: "/settings",
    get title() {
      return m.window_title_settings();
    },
    get description() {
      return m.window_description_settings();
    },
  },
  inspector: {
    kind: "inspector",
    presentation: "pane",
    defaultPath: "/inspector",
    get title() {
      return m.window_title_inspector();
    },
    get description() {
      return m.window_description_inspector();
    },
  },
  popout: {
    kind: "popout",
    presentation: "standalone",
    defaultPath: "/window",
    get title() {
      return m.window_title_popout();
    },
    get description() {
      return m.window_description_popout();
    },
  },
};

export interface ResolvedWindowTarget {
  readonly kind: "settings";
  readonly path: SettingsPath;
  readonly title: string;
  readonly description: string;
}

export interface EmbeddedPaneTarget {
  readonly kind: "inspector";
  readonly sessionId: string;
  readonly path: InspectorPath;
  readonly title: string;
  readonly description: string;
}

export function resolveWindowTarget(request: OpenWindowRequest): ResolvedWindowTarget {
  const descriptor = WINDOW_DESCRIPTORS[request.kind];
  return {
    kind: request.kind,
    path: request.path ?? "/settings",
    get title() {
      return request.title ?? descriptor.title;
    },
    get description() {
      return descriptor.description;
    },
  };
}

export function buildInspectorPath(
  sessionId: string,
  tab: InspectorTab = DEFAULT_INSPECTOR_TAB,
): InspectorPath {
  const normalized = encodeURIComponent(sessionId.trim());
  return `/inspector/${normalized}/${tab}`;
}

/**
 * Pop-outs open a clean URL. Authentication is handed off in memory over the
 * same-origin `WindowBridge` handshake, never through a `#token=` fragment.
 */
export function buildPopoutWindowPath(windowId: string): PopoutWindowPath {
  return `/window/${encodeURIComponent(windowId)}`;
}

export function resolveInspectorTarget(
  sessionId: string,
  tab: InspectorTab = DEFAULT_INSPECTOR_TAB,
): EmbeddedPaneTarget {
  const descriptor = WINDOW_DESCRIPTORS.inspector;
  return {
    kind: "inspector",
    sessionId,
    path: buildInspectorPath(sessionId, tab),
    get title() {
      return descriptor.title;
    },
    get description() {
      return descriptor.description;
    },
  };
}

/**
 * Web-only URL builder for opening a child window inside an iframe.
 * Appends the fragment bearer token when present so same-origin sub-windows
 * boot authenticated without exposing the token in HTTP requests or logs.
 */
export function buildWebWindowUrl(path: WindowPath, token?: string): string {
  return appendTokenHash(path, token);
}
