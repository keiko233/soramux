// SPDX-License-Identifier: AGPL-3.0-or-later

import type { GroupviewPanelState, Orientation, SerializedDockview } from "dockview-react";
import {
  dockPanelId,
  type DockPanelParams,
  type WorkspaceLayoutStorage,
  type WorkspacePreset,
} from "../../../../features/dock/dock-types";

const HORIZONTAL = "HORIZONTAL" as Orientation;
const POPOUT_PRESET_ID = "popout-workspace";

/**
 * Pop-outs hydrate only the transferred panels; the main window's persisted
 * preset must never leak the full default layout into a child window (that
 * would spawn duplicate terminal controllers). This builds an in-memory
 * single-group preset from the mounted descriptors and a storage adapter that
 * exposes it as the pop-out's active layout without touching `localStorage`.
 */
export function createPopoutLayoutStorage(
  windowId: string,
  panels: readonly DockPanelParams[],
): {
  readonly presetId: string;
  readonly storage: WorkspaceLayoutStorage;
} {
  const presetId = `${POPOUT_PRESET_ID}:${windowId}`;
  const preset = buildPreset(presetId, panels);
  const storage: WorkspaceLayoutStorage = {
    async loadPresets() {
      return [preset];
    },
    async savePreset() {
      // Pop-out layouts are ephemeral; saving belongs to the main workspace.
    },
    async deletePreset() {
      // No persisted pop-out presets exist to delete.
    },
    async loadActivePresetId() {
      return presetId;
    },
    async setActivePresetId() {
      // Selection is fixed for the pop-out's lifetime.
    },
  };
  return { presetId, storage };
}

function buildPreset(presetId: string, panels: readonly DockPanelParams[]): WorkspacePreset {
  const panelStates: Record<string, GroupviewPanelState> = {};
  const ids: string[] = [];
  for (const params of panels) {
    const id = dockPanelId(params.kind, params.instanceId);
    ids.push(id);
    panelStates[id] = {
      id,
      contentComponent: params.kind,
      ...(params.title === undefined ? {} : { title: params.title }),
      params,
      ...(params.kind === "terminal" ? { renderer: "always" as const } : {}),
    };
  }
  const layout: SerializedDockview = {
    grid: {
      root: {
        type: "leaf",
        data: {
          id: "popout",
          views: ids,
          ...(ids[0] === undefined ? {} : { activeView: ids[0] }),
        },
        size: 1000,
      },
      height: 800,
      width: 1000,
      orientation: HORIZONTAL,
    },
    panels: panelStates,
    activeGroup: "popout",
  };
  return {
    id: presetId,
    name: "Pop-out",
    source: "custom",
    schemaVersion: 1,
    layout,
  };
}
