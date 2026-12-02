// SPDX-License-Identifier: AGPL-3.0-or-later

import { appendTokenHash } from "../api/transport";

export type WindowKind = "main" | "settings";

export type SettingsPath =
  | "/settings"
  | "/settings/peers"
  | "/settings/agents"
  | "/settings/accounts"
  | "/settings/accounts/new"
  | "/settings/worktrees";

export interface OpenWindowRequest {
  readonly kind: "settings";
  readonly path?: SettingsPath;
  readonly title?: string;
}

export interface WindowDescriptor {
  readonly kind: WindowKind;
  readonly defaultPath: string;
  readonly title: string;
  readonly description: string;
}

export const WINDOW_DESCRIPTORS: Record<WindowKind, WindowDescriptor> = {
  main: {
    kind: "main",
    defaultPath: "/",
    title: "soramux",
    description: "Multi-agent workspace",
  },
  settings: {
    kind: "settings",
    defaultPath: "/settings",
    title: "Settings",
    description: "Cluster peers, detected agents, accounts, and worktree diagnostics.",
  },
};

export interface ResolvedWindowTarget {
  readonly kind: "settings";
  readonly path: SettingsPath;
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

/**
 * Web-only URL builder for opening a child window inside an iframe.
 * Appends the fragment bearer token when present so same-origin sub-windows
 * boot authenticated without exposing the token in HTTP requests or logs.
 */
export function buildWebWindowUrl(path: SettingsPath, token?: string): string {
  return appendTokenHash(path, token);
}
