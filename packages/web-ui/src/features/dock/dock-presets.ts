// SPDX-License-Identifier: AGPL-3.0-or-later

import type {
  DockviewApi,
  GroupviewPanelState,
  Orientation,
  SerializedDockview,
} from "dockview-react";
import { z } from "zod";
import {
  dockPanelId,
  toDockPanelParams,
  type DockPanelKind,
  type DockPanelParams,
  type WorkspaceLayoutStorage,
  type WorkspacePreset,
  type WorkspacePresetId,
  type WorkspacePresetSummary,
} from "./dock-types";

export const DOCK_PRESETS_STORAGE_KEY = "soramux.dock.presets.v1";
export const DOCK_ACTIVE_PRESET_STORAGE_KEY = "soramux.dock.active.v1";

const BUILTIN_SESSION_ID = "preset";
const HORIZONTAL = "HORIZONTAL" as Orientation;

export const BUILTIN_WORKSPACE_PRESETS: readonly WorkspacePreset[] = [
  {
    id: "default",
    name: "Default",
    source: "builtin",
    schemaVersion: 1,
    layout: buildDefaultLayout(),
  },
  {
    id: "review",
    name: "Review",
    source: "builtin",
    schemaVersion: 1,
    layout: buildReviewLayout(),
  },
  {
    id: "terminal-focus",
    name: "Terminal Focus",
    source: "builtin",
    schemaVersion: 1,
    layout: buildTerminalFocusLayout(),
  },
  {
    id: "frontend",
    name: "Frontend",
    source: "builtin",
    schemaVersion: 1,
    layout: buildFrontendLayout(),
  },
];

const BUILTIN_WORKSPACE_PRESET_IDS: readonly WorkspacePresetId[] = BUILTIN_WORKSPACE_PRESETS.map(
  (preset) => preset.id,
);

export function findBuiltinPreset(presetId: WorkspacePresetId): WorkspacePreset | undefined {
  return BUILTIN_WORKSPACE_PRESETS.find((preset) => preset.id === presetId);
}

export function isBuiltinPresetId(presetId: WorkspacePresetId): boolean {
  return BUILTIN_WORKSPACE_PRESET_IDS.includes(presetId);
}

export function loadBuiltinPreset(presetId: WorkspacePresetId): WorkspacePreset {
  const preset = findBuiltinPreset(presetId);
  if (preset === undefined) {
    throw new Error(`Unknown built-in workspace preset: ${presetId}`);
  }
  return preset;
}

/** Applies a preset layout to a live `DockviewApi` atomically. */
export function applyPresetLayout(api: DockviewApi, preset: WorkspacePreset): void {
  api.fromJSON(preset.layout);
}

/** Captures the live layout as a reusable preset payload. */
export function captureWorkspaceLayout(api: DockviewApi): SerializedDockview {
  return api.toJSON();
}

/**
 * Builds a stable session-scoped panel params object. `instanceId` defaults to
 * the panel kind so a preset/`openPanel` call for the same kind yields the same
 * panel id (`changes:changes`), which keeps `default` deterministic.
 */
export function buildPanelParams(
  kind: DockPanelKind,
  sessionId: string,
  options?: { readonly instanceId?: string; readonly title?: string; readonly iframeUrl?: string },
): DockPanelParams {
  return {
    kind,
    sessionId,
    instanceId: options?.instanceId ?? kind,
    ...(options?.title === undefined ? {} : { title: options.title }),
    ...(options?.iframeUrl === undefined ? {} : { iframeUrl: options.iframeUrl }),
  };
}

/**
 * Emits a preset with stable session ids. The preset builders use a placeholder
 * session id, then `materializePreset` rewrites every panel's `sessionId` to the
 * workspace's active session before it is applied or saved.
 */
export function materializePreset(preset: WorkspacePreset, sessionId: string): WorkspacePreset {
  const panels: Record<string, GroupviewPanelState> = {};
  for (const [panelId, panelState] of Object.entries(preset.layout.panels)) {
    const params = toDockPanelParams(panelState.params);
    panels[panelId] = {
      ...panelState,
      ...(params === undefined ? {} : { params: { ...params, sessionId } }),
    };
  }
  return {
    ...preset,
    layout: { ...preset.layout, panels },
  };
}

interface DockGroupViewState {
  readonly id: string;
  views: string[];
  readonly activeView?: string;
}

function group(id: string, views: readonly string[], activeView?: string): DockGroupViewState {
  return {
    id,
    views: [...views],
    ...(activeView === undefined ? {} : { activeView }),
  };
}

function panel(kind: DockPanelKind, sessionId: string): GroupviewPanelState {
  return {
    id: dockPanelId(kind, kind),
    contentComponent: kind,
    title: kind,
    params: { kind, sessionId, instanceId: kind },
    ...(kind === "terminal" || kind === "transcript" ? { renderer: "always" as const } : {}),
  };
}

function buildDefaultLayout(): SerializedDockview {
  const transcript = panel("transcript", BUILTIN_SESSION_ID);
  const inspector = group(
    "inspector",
    ["changes", "context", "files", "terminal"].map((kind) =>
      dockPanelId(kind as DockPanelKind, kind as DockPanelKind),
    ),
    "changes:changes",
  );
  return {
    grid: {
      root: {
        type: "branch",
        data: [
          {
            type: "leaf",
            data: group("transcript", ["transcript:transcript"], "transcript:transcript"),
            size: 660,
          },
          { type: "leaf", data: inspector, size: 340 },
        ],
        size: 1000,
      },
      height: 800,
      width: 1000,
      orientation: HORIZONTAL,
    },
    panels: {
      "transcript:transcript": transcript,
      "changes:changes": panel("changes", BUILTIN_SESSION_ID),
      "context:context": panel("context", BUILTIN_SESSION_ID),
      "files:files": panel("files", BUILTIN_SESSION_ID),
      "terminal:terminal": panel("terminal", BUILTIN_SESSION_ID),
    },
    activeGroup: "transcript",
  };
}

function buildReviewLayout(): SerializedDockview {
  const right = {
    type: "branch" as const,
    data: [
      {
        type: "leaf" as const,
        data: group("changes", ["changes:changes"], "changes:changes"),
        size: 400,
      },
      {
        type: "leaf" as const,
        data: group("files", ["files:files"], "files:files"),
        size: 400,
      },
    ],
    size: 550,
  };
  return {
    grid: {
      root: {
        type: "branch",
        data: [
          {
            type: "leaf",
            data: group("transcript", ["transcript:transcript"], "transcript:transcript"),
            size: 450,
          },
          right,
        ],
        size: 1000,
      },
      height: 800,
      width: 1000,
      orientation: HORIZONTAL,
    },
    panels: {
      "transcript:transcript": panel("transcript", BUILTIN_SESSION_ID),
      "changes:changes": panel("changes", BUILTIN_SESSION_ID),
      "files:files": panel("files", BUILTIN_SESSION_ID),
    },
    activeGroup: "transcript",
  };
}

function buildTerminalFocusLayout(): SerializedDockview {
  const left = {
    type: "branch" as const,
    data: [
      {
        type: "leaf" as const,
        data: group("transcript", ["transcript:transcript"], "transcript:transcript"),
        size: 520,
      },
      {
        type: "leaf" as const,
        data: group("terminal", ["terminal:terminal"], "terminal:terminal"),
        size: 280,
      },
    ],
    size: 750,
  };
  const right = {
    type: "branch" as const,
    data: [
      {
        type: "leaf" as const,
        data: group("changes", ["changes:changes"], "changes:changes"),
        size: 400,
      },
      {
        type: "leaf" as const,
        data: group("files", ["files:files"], "files:files"),
        size: 400,
      },
    ],
    size: 250,
  };
  return {
    grid: {
      root: {
        type: "branch",
        data: [
          { type: "branch", data: left.data, size: 750 },
          { type: "branch", data: right.data, size: 250 },
        ],
        size: 1000,
      },
      height: 800,
      width: 1000,
      orientation: HORIZONTAL,
    },
    panels: {
      "transcript:transcript": panel("transcript", BUILTIN_SESSION_ID),
      "terminal:terminal": panel("terminal", BUILTIN_SESSION_ID),
      "changes:changes": panel("changes", BUILTIN_SESSION_ID),
      "files:files": panel("files", BUILTIN_SESSION_ID),
    },
    activeGroup: "transcript",
  };
}

function buildFrontendLayout(): SerializedDockview {
  const right = {
    type: "branch" as const,
    data: [
      {
        type: "leaf" as const,
        data: group("preview", ["iframe:iframe"], "iframe:iframe"),
        size: 500,
      },
      {
        type: "leaf" as const,
        data: group("inspector", ["changes:changes", "terminal:terminal"], "changes:changes"),
        size: 300,
      },
    ],
    size: 580,
  };
  return {
    grid: {
      root: {
        type: "branch",
        data: [
          {
            type: "leaf",
            data: group("transcript", ["transcript:transcript"], "transcript:transcript"),
            size: 420,
          },
          right,
        ],
        size: 1000,
      },
      height: 800,
      width: 1000,
      orientation: HORIZONTAL,
    },
    panels: {
      "transcript:transcript": panel("transcript", BUILTIN_SESSION_ID),
      "iframe:iframe": panel("iframe", BUILTIN_SESSION_ID),
      "changes:changes": panel("changes", BUILTIN_SESSION_ID),
      "terminal:terminal": panel("terminal", BUILTIN_SESSION_ID),
    },
    activeGroup: "transcript",
  };
}

const groupPanelViewStateSchema = z
  .object({
    id: z.string().min(1),
    views: z.array(z.string().min(1)),
    activeView: z.string().optional(),
    hideHeader: z.boolean().optional(),
    headerPosition: z.enum(["top", "bottom", "left", "right"]).optional(),
    locked: z.union([z.boolean(), z.literal("no-drop-target")]).optional(),
    skipSetActive: z.boolean().optional(),
    initialWidth: z.number().optional(),
    initialHeight: z.number().optional(),
  })
  .passthrough();

const panelStateSchema = z
  .object({
    id: z.string().min(1),
    contentComponent: z.string().optional(),
    tabComponent: z.string().optional(),
    title: z.string().optional(),
    renderer: z.enum(["onlyWhenVisible", "always"]).optional(),
    params: z.record(z.string(), z.unknown()).optional(),
  })
  .passthrough();

const gridObjectSchema: z.ZodType<unknown> = z.lazy(() =>
  z.object({
    type: z.enum(["leaf", "branch"]),
    data: z.union([groupPanelViewStateSchema, z.array(gridObjectSchema)]),
    size: z.number().optional(),
    visible: z.boolean().optional(),
  }),
);

const serializedDockviewSchema = z
  .object({
    grid: z.object({
      root: gridObjectSchema,
      height: z.number().nonnegative(),
      width: z.number().nonnegative(),
      orientation: z.enum(["HORIZONTAL", "VERTICAL"]),
    }),
    panels: z.record(z.string(), panelStateSchema),
    activeGroup: z.string().optional(),
    floatingGroups: z.array(z.record(z.string(), z.unknown())).optional(),
    popoutGroups: z.array(z.record(z.string(), z.unknown())).optional(),
  })
  .passthrough();

const workspacePresetSchema = z
  .object({
    id: z.string().min(1).max(64),
    name: z.string().min(1).max(80),
    source: z.enum(["builtin", "custom"]),
    schemaVersion: z.literal(1),
    layout: serializedDockviewSchema,
    updatedAt: z.number().optional(),
  })
  .passthrough();

const presetStoreSchema = z
  .object({
    schemaVersion: z.literal(1),
    presets: z.array(workspacePresetSchema),
  })
  .passthrough();

export function parseStoredWorkspacePresets(raw: string | null): WorkspacePreset[] {
  if (raw === null || raw.trim().length === 0) {
    return [];
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return [];
  }
  const result = presetStoreSchema.safeParse(parsed);
  if (!result.success) {
    return [];
  }
  // Custom presets only: built-ins are regenerated on every load so a stale
  // cached copy can never shadow a newer built-in layout.
  const presets: WorkspacePreset[] = [];
  for (const candidate of result.data.presets) {
    if (candidate.source !== "custom") {
      continue;
    }
    if (!serializedDockviewSchema.safeParse(candidate.layout).success) {
      continue;
    }
    presets.push({
      id: candidate.id,
      name: candidate.name,
      source: "custom",
      schemaVersion: 1,
      layout: candidate.layout as unknown as SerializedDockview,
      ...(candidate.updatedAt === undefined ? {} : { updatedAt: candidate.updatedAt }),
    });
  }
  return presets;
}

export function serializeWorkspacePresets(presets: readonly WorkspacePreset[]): string {
  return JSON.stringify({
    schemaVersion: 1,
    presets: presets.filter((preset) => preset.source === "custom"),
  });
}

export function validateWorkspacePreset(input: unknown): WorkspacePreset | undefined {
  const result = workspacePresetSchema.safeParse(input);
  if (!result.success) {
    return undefined;
  }
  return {
    id: result.data.id,
    name: result.data.name,
    source: result.data.source,
    schemaVersion: 1,
    layout: result.data.layout as unknown as SerializedDockview,
    ...(result.data.updatedAt === undefined ? {} : { updatedAt: result.data.updatedAt }),
  };
}

export function allWorkspacePresets(
  customPresets: readonly WorkspacePreset[],
): readonly WorkspacePreset[] {
  return [...BUILTIN_WORKSPACE_PRESETS, ...customPresets];
}

export function workspacePresetSummaries(
  customPresets: readonly WorkspacePreset[],
): readonly WorkspacePresetSummary[] {
  return allWorkspacePresets(customPresets).map((preset) => ({
    id: preset.id,
    name: preset.name,
    source: preset.source,
    ...(preset.updatedAt === undefined ? {} : { updatedAt: preset.updatedAt }),
  }));
}

function readJson(raw: string | null): unknown {
  if (raw === null) {
    return undefined;
  }
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}

/**
 * Default `WorkspaceLayoutStorage` backed by `localStorage`, zod-validated on
 * read. Wave 2 can wrap this in a daemon-backed adapter (RPC writes + a local
 * mirror); the rest of `DockWorkspace` only speaks this interface.
 */
export function createLocalStorageWorkspaceStorage(storage?: Storage): WorkspaceLayoutStorage {
  const resolve = (): Storage | undefined => storage ?? globalThis.localStorage;
  const loadPresets = async (): Promise<readonly WorkspacePreset[]> => {
    const target = resolve();
    if (target === undefined) {
      return [];
    }
    try {
      return parseStoredWorkspacePresets(target.getItem(DOCK_PRESETS_STORAGE_KEY));
    } catch {
      return [];
    }
  };
  return {
    loadPresets,
    async savePreset(preset) {
      const target = resolve();
      if (target === undefined || preset.source !== "custom") {
        return;
      }
      const current = await loadPresets();
      const next = [...current.filter((item) => item.id !== preset.id), preset];
      target.setItem(DOCK_PRESETS_STORAGE_KEY, serializeWorkspacePresets(next));
    },
    async deletePreset(presetId) {
      const target = resolve();
      if (target === undefined) {
        return;
      }
      const current = await loadPresets();
      target.setItem(
        DOCK_PRESETS_STORAGE_KEY,
        serializeWorkspacePresets(current.filter((item) => item.id !== presetId)),
      );
    },
    async loadActivePresetId() {
      const target = resolve();
      if (target === undefined) {
        return undefined;
      }
      try {
        const value: unknown = readJson(target.getItem(DOCK_ACTIVE_PRESET_STORAGE_KEY));
        return typeof value === "string" && value.length > 0 ? value : undefined;
      } catch {
        return undefined;
      }
    },
    async setActivePresetId(presetId) {
      const target = resolve();
      if (target === undefined) {
        return;
      }
      if (presetId === undefined) {
        target.removeItem(DOCK_ACTIVE_PRESET_STORAGE_KEY);
        return;
      }
      target.setItem(DOCK_ACTIVE_PRESET_STORAGE_KEY, JSON.stringify(presetId));
    },
  };
}

export const localStorageWorkspaceStorage: WorkspaceLayoutStorage =
  createLocalStorageWorkspaceStorage();

export function customPresetId(baseName: string, existing: readonly WorkspacePreset[]): string {
  const slug =
    baseName
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48) || "workspace";
  const taken = new Set(existing.map((preset) => preset.id));
  if (!taken.has(slug) && !isBuiltinPresetId(slug)) {
    return slug;
  }
  for (let index = 2; ; index += 1) {
    const candidate = `${slug}-${index}`;
    if (!taken.has(candidate) && !isBuiltinPresetId(candidate)) {
      return candidate;
    }
  }
}

function firstPanelIdForKind(layout: SerializedDockview, kind: DockPanelKind): string | undefined {
  for (const [panelId, panelState] of Object.entries(layout.panels)) {
    const params = toDockPanelParams(panelState.params);
    if (params?.kind === kind) {
      return panelId;
    }
  }
  return undefined;
}

export function layoutContainsPanelKind(layout: SerializedDockview, kind: DockPanelKind): boolean {
  return firstPanelIdForKind(layout, kind) !== undefined;
}
