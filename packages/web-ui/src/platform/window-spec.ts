// SPDX-License-Identifier: AGPL-3.0-or-later

import { appendTokenHash } from "../api/transport";

export type WindowKind = "main" | "settings" | "inspector";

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
    title: "soramux",
    description: "Multi-agent workspace",
  },
  settings: {
    kind: "settings",
    presentation: "dialog",
    defaultPath: "/settings",
    title: "Settings",
    description: "Cluster peers, detected agents, accounts, and worktree diagnostics.",
  },
  inspector: {
    kind: "inspector",
    presentation: "pane",
    defaultPath: "/inspector",
    title: "Session Inspector",
    description: "Git changes, context usage, PTY terminal, and worktree files for a session.",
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
    title: request.title ?? descriptor.title,
    description: descriptor.description,
  };
}

export function buildInspectorPath(
  sessionId: string,
  tab: InspectorTab = DEFAULT_INSPECTOR_TAB,
): InspectorPath {
  const normalized = encodeURIComponent(sessionId.trim());
  return `/inspector/${normalized}/${tab}`;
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
    title: descriptor.title,
    description: descriptor.description,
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
