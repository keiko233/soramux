// SPDX-License-Identifier: AGPL-3.0-or-later

import type { SerializedDockview } from "dockview-react";

/**
 * Unified panel kinds shown inside a `DockviewReact` workspace. The old split
 * `PanelId` union is gone: every in-window dockable surface is one of these.
 */
export type DockPanelKind = "transcript" | "changes" | "context" | "files" | "terminal" | "iframe";

const DOCK_PANEL_KINDS: readonly DockPanelKind[] = [
  "transcript",
  "changes",
  "context",
  "files",
  "terminal",
  "iframe",
];

/** Kinds offered in the Dock toolbar `Panels` menu (including Live Preview). */
export const USER_DOCK_PANEL_KINDS: readonly DockPanelKind[] = [
  "transcript",
  "changes",
  "files",
  "context",
  "terminal",
  "iframe",
];

export interface DockPanelParams {
  readonly kind: DockPanelKind;
  readonly sessionId: string;
  /** Stable per-panel id fragment; panel ids are `${kind}:${instanceId}`. */
  readonly instanceId: string;
  /**
   * When true the panel follows the main window's session switches; when
   * false it stays pinned to `sessionId`.
   */
  readonly followActiveSession?: boolean;
  /** Optional same-origin URL when `kind === "iframe"`. */
  readonly iframeUrl?: string;
  readonly title?: string;
}

export type WorkspacePresetId =
  "default" | "review" | "terminal-focus" | "frontend" | (string & {});

type WorkspacePresetSource = "builtin" | "custom";

export interface WorkspacePreset {
  readonly id: WorkspacePresetId;
  readonly name: string;
  readonly source: WorkspacePresetSource;
  /**
   * Layout JSON schema version. Always `1` for now; the daemon contract
   * (`WorkspaceLayoutPreset.schema_version`) mirrors this.
   */
  readonly schemaVersion: 1;
  readonly layout: SerializedDockview;
  readonly updatedAt?: number;
}

export interface WorkspacePresetSummary {
  readonly id: WorkspacePresetId;
  readonly name: string;
  readonly source: WorkspacePresetSource;
  readonly updatedAt?: number;
}

/**
 * Persistence seam for workspace presets and the active preset id.
 *
 * The default implementation is a zod-validated `localStorage` cache. Wave 2
 * backs the same interface with `WorkspaceService.ListWorkspaceLayouts` /
 * `SaveWorkspaceLayout` / `DeleteWorkspaceLayout` (plus a `localStorage`
 * mirror for zero-flicker startup), so `DockWorkspace` never needs to change.
 */
export interface WorkspaceLayoutStorage {
  loadPresets(): Promise<readonly WorkspacePreset[]>;
  savePreset(preset: WorkspacePreset): Promise<void>;
  deletePreset(presetId: WorkspacePresetId): Promise<void>;
  loadActivePresetId(): Promise<WorkspacePresetId | undefined>;
  setActivePresetId(presetId: WorkspacePresetId | undefined): Promise<void>;
}

export const DEFAULT_WORKSPACE_PRESET_ID: WorkspacePresetId = "default";

/** Cross-window dock tab drag payload (Wave 2 `PopoutManager` consumes it). */
export const DOCK_ITEM_MIME = "application/x-soramux-dock-item";

export interface DockDragPayload {
  readonly workspaceId: string;
  readonly sourceWindowId: string;
  readonly panelId: string;
  readonly params: DockPanelParams;
}

export function dockPanelId(kind: DockPanelKind, instanceId: string): string {
  return `${kind}:${instanceId}`;
}

function isDockPanelKind(value: unknown): value is DockPanelKind {
  return typeof value === "string" && (DOCK_PANEL_KINDS as readonly string[]).includes(value);
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/** Narrows arbitrary `dockview` panel params (from JSON restore) to ours. */
export function toDockPanelParams(params: unknown): DockPanelParams | undefined {
  if (!isRecord(params)) {
    return undefined;
  }
  const kind = params.kind === "preview" ? "iframe" : params.kind;
  const sessionId = params.sessionId;
  const instanceId = params.instanceId;
  if (
    !isDockPanelKind(kind) ||
    typeof sessionId !== "string" ||
    sessionId.length === 0 ||
    typeof instanceId !== "string" ||
    instanceId.length === 0
  ) {
    return undefined;
  }
  return {
    kind,
    sessionId,
    instanceId,
    ...(params.followActiveSession === true ? { followActiveSession: true } : {}),
    ...(typeof params.iframeUrl === "string" ? { iframeUrl: params.iframeUrl } : {}),
    ...(typeof params.title === "string" ? { title: params.title } : {}),
  };
}
