// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
  BUILTIN_WORKSPACE_PRESETS,
  DOCK_ACTIVE_PRESET_STORAGE_KEY,
  DOCK_PRESETS_STORAGE_KEY,
  allWorkspacePresets,
  applyPresetLayout,
  buildPanelParams,
  captureWorkspaceLayout,
  createLocalStorageWorkspaceStorage,
  customPresetId,
  findBuiltinPreset,
  isBuiltinPresetId,
  layoutContainsPanelKind,
  loadBuiltinPreset,
  materializePreset,
  parseStoredWorkspacePresets,
  serializeWorkspacePresets,
  validateWorkspacePreset,
  workspacePresetSummaries,
} from "./dock-presets";
import { toDockPanelParams, type WorkspacePreset } from "./dock-types";

interface GridBranch {
  readonly type: "branch";
  readonly data: readonly unknown[];
  readonly size?: number;
}

function asBranch(node: unknown): GridBranch {
  if (
    typeof node !== "object" ||
    node === null ||
    (node as { type?: unknown }).type !== "branch" ||
    !Array.isArray((node as { data?: unknown }).data)
  ) {
    throw new Error("expected a grid branch");
  }
  return node as GridBranch;
}

function leafViews(node: unknown): readonly string[] {
  if (typeof node !== "object" || node === null || (node as { type?: unknown }).type !== "leaf") {
    throw new Error("expected a grid leaf");
  }
  const data = (node as { data?: { views?: unknown } }).data;
  return Array.isArray(data?.views) ? (data.views as readonly string[]) : [];
}

function groupIdsFromLayout(preset: (typeof BUILTIN_WORKSPACE_PRESETS)[number]): string[] {
  const ids: string[] = [];
  const visit = (node: unknown): void => {
    if (typeof node !== "object" || node === null) {
      return;
    }
    const record = node as { type?: string; data?: unknown };
    if (record.type === "leaf") {
      const data = record.data as { id?: unknown } | undefined;
      if (typeof data?.id === "string") {
        ids.push(data.id);
      }
      return;
    }
    if (record.type === "branch" && Array.isArray(record.data)) {
      for (const child of record.data) {
        visit(child);
      }
    }
  };
  visit(preset.layout.grid.root);
  return ids;
}

function classMemoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key: string) => map.get(key) ?? null,
    key: (index: number) => [...map.keys()][index] ?? null,
    removeItem: (key: string) => {
      map.delete(key);
    },
    setItem: (key: string, value: string) => {
      map.set(key, value);
    },
  };
}

function customPreset(overrides?: Partial<WorkspacePreset>): WorkspacePreset {
  return {
    id: "custom-review",
    name: "My review",
    source: "custom",
    schemaVersion: 1,
    layout: BUILTIN_WORKSPACE_PRESETS[0]!.layout,
    updatedAt: 1_760_000_000_000,
    ...overrides,
  };
}

describe("built-in workspace presets", () => {
  it("exposes the four built-in workspace presets in order", () => {
    expect(BUILTIN_WORKSPACE_PRESETS.map((preset) => preset.id)).toEqual([
      "default",
      "review",
      "terminal-focus",
      "frontend",
    ]);
    expect(BUILTIN_WORKSPACE_PRESETS.every((preset) => preset.source === "builtin")).toBe(true);
  });

  it("builds deterministic, unique panel ids and expected kinds", () => {
    const defaultPreset = loadBuiltinPreset("default");
    expect(groupIdsFromLayout(defaultPreset)).toEqual(["transcript", "inspector"]);
    expect(Object.keys(defaultPreset.layout.panels).sort()).toEqual([
      "changes:changes",
      "context:context",
      "files:files",
      "terminal:terminal",
      "transcript:transcript",
    ]);
    expect(defaultPreset).toEqual(loadBuiltinPreset("default"));
    expect(defaultPreset).toBe(loadBuiltinPreset("default"));
    expect(defaultPreset.layout.panels["terminal:terminal"]?.renderer).toBe("always");
  });

  it("splits Default transcript left ~66% and inspector right ~34%", () => {
    const layout = loadBuiltinPreset("default").layout;
    const root = asBranch(layout.grid.root);
    const sizes = root.data.map((child) => (child as { size?: number }).size);
    expect(sizes).toEqual([660, 340]);
    expect(leafViews(root.data[1])).toEqual([
      "changes:changes",
      "context:context",
      "files:files",
      "terminal:terminal",
    ]);
  });

  it("lays Review out as transcript left, Changes top-right, Files bottom-right", () => {
    const layout = loadBuiltinPreset("review").layout;
    const root = asBranch(layout.grid.root);
    expect((root.data[0] as { size?: number }).size).toBe(450);
    const right = asBranch(root.data[1]);
    expect(right.data.map((child) => (child as { type?: string }).type)).toEqual(["leaf", "leaf"]);
    expect(leafViews(right.data[0])).toEqual(["changes:changes"]);
    expect(leafViews(right.data[1])).toEqual(["files:files"]);
  });

  it("lays Terminal Focus out as transcript top, terminal bottom, inspector right", () => {
    const layout = loadBuiltinPreset("terminal-focus").layout;
    const root = asBranch(layout.grid.root);
    expect((root.data[0] as { size?: number }).size).toBe(750);
    expect((root.data[1] as { size?: number }).size).toBe(250);
    expect(layoutContainsPanelKind(layout, "terminal")).toBe(true);
    expect(layoutContainsPanelKind(layout, "changes")).toBe(true);
    expect(layoutContainsPanelKind(layout, "files")).toBe(true);
  });

  it("lays Frontend out as transcript left, Preview top-right, Changes and Terminal bottom-right", () => {
    const layout = loadBuiltinPreset("frontend").layout;
    const root = asBranch(layout.grid.root);
    expect((root.data[0] as { size?: number }).size).toBe(420);
    const right = asBranch(root.data[1]);
    expect(leafViews(right.data[0])).toEqual(["iframe:iframe"]);
    expect(leafViews(right.data[1])).toEqual(["changes:changes", "terminal:terminal"]);
    expect(layoutContainsPanelKind(layout, "iframe")).toBe(true);
    expect(layoutContainsPanelKind(layout, "changes")).toBe(true);
    expect(layoutContainsPanelKind(layout, "terminal")).toBe(true);
  });

  it("identifies built-in ids and rejects unknown presets", () => {
    expect(isBuiltinPresetId("default")).toBe(true);
    expect(isBuiltinPresetId("review")).toBe(true);
    expect(isBuiltinPresetId("frontend")).toBe(true);
    expect(isBuiltinPresetId("custom-review")).toBe(false);
    expect(findBuiltinPreset("review")?.name).toBe("Review");
    expect(findBuiltinPreset("missing")).toBeUndefined();
    expect(() => loadBuiltinPreset("missing")).toThrow(/Unknown built-in workspace preset/);
  });
});

describe("panel params and materialization", () => {
  it("derives stable panel ids and converts session params", () => {
    const params = buildPanelParams("changes", "sess-1");
    expect(params).toEqual({ kind: "changes", sessionId: "sess-1", instanceId: "changes" });
    expect(toDockPanelParams(params)).toEqual(params);
    expect(toDockPanelParams({ kind: "changes" })).toBeUndefined();
    expect(toDockPanelParams({ kind: "unknown", sessionId: "s", instanceId: "i" })).toBeUndefined();
    expect(buildPanelParams("changes", "sess-1", { instanceId: "changes-2" })).toMatchObject({
      instanceId: "changes-2",
    });
  });

  it("materializes preset panel params with the target session", () => {
    const preset = loadBuiltinPreset("default");
    const materialized = materializePreset(preset, "sess-42");
    expect(materialized.id).toBe("default");
    for (const panel of Object.values(materialized.layout.panels)) {
      expect((panel.params as { sessionId?: string } | undefined)?.sessionId).toBe("sess-42");
    }
    expect(materialized.layout.grid).toEqual(preset.layout.grid);
  });

  it("does not mutate the stored built-in preset when materializing", () => {
    const preset = loadBuiltinPreset("review");
    const before = JSON.stringify(preset.layout);
    materializePreset(preset, "sess-other");
    expect(JSON.stringify(preset.layout)).toBe(before);
  });
});

describe("preset serialization and validation", () => {
  it("round-trips custom presets via serialize/parse", () => {
    const custom = customPreset();
    const raw = serializeWorkspacePresets([custom]);
    expect(parseStoredWorkspacePresets(raw)).toEqual([custom]);
  });

  it("ignores built-in presets in the cache", () => {
    const raw = serializeWorkspacePresets([loadBuiltinPreset("default")]);
    expect(JSON.parse(raw).presets).toEqual([]);
    expect(parseStoredWorkspacePresets(raw)).toEqual([]);
  });

  it("rejects malformed JSON and invalid layouts", () => {
    expect(parseStoredWorkspacePresets(null)).toEqual([]);
    expect(parseStoredWorkspacePresets("")).toEqual([]);
    expect(parseStoredWorkspacePresets("{not json")).toEqual([]);
    expect(parseStoredWorkspacePresets(JSON.stringify({ schemaVersion: 2, presets: [] }))).toEqual(
      [],
    );
    expect(
      parseStoredWorkspacePresets(
        JSON.stringify({
          schemaVersion: 1,
          presets: [{ ...customPreset(), layout: { grid: "broken" } }],
        }),
      ),
    ).toEqual([]);
  });

  it("validates individual preset payloads", () => {
    expect(validateWorkspacePreset(customPreset())).toEqual(customPreset());
    expect(validateWorkspacePreset({ ...customPreset(), schemaVersion: 2 })).toBeUndefined();
    expect(validateWorkspacePreset({ ...customPreset(), name: "" })).toBeUndefined();
    expect(validateWorkspacePreset({ ...customPreset(), id: "x".repeat(65) })).toBeUndefined();
    expect(validateWorkspacePreset("nope")).toBeUndefined();
  });

  it("returns summaries for built-ins and custom presets", () => {
    const custom = customPreset();
    expect(workspacePresetSummaries([custom]).map((summary) => summary.id)).toEqual([
      "default",
      "review",
      "terminal-focus",
      "frontend",
      "custom-review",
    ]);
    expect(allWorkspacePresets([custom]).length).toBe(5);
    expect(workspacePresetSummaries([custom])[4]).toEqual({
      id: "custom-review",
      name: "My review",
      source: "custom",
      updatedAt: 1_760_000_000_000,
    });
  });
});

describe("localStorage workspace storage", () => {
  it("saves, lists, deletes, and tracks the active preset", async () => {
    const memory = classMemoryStorage();
    const storage = createLocalStorageWorkspaceStorage(memory);
    expect(await storage.loadPresets()).toEqual([]);
    expect(await storage.loadActivePresetId()).toBeUndefined();

    const preset = customPreset();
    await storage.savePreset(preset);
    expect(await storage.loadPresets()).toEqual([preset]);
    expect(memory.getItem(DOCK_PRESETS_STORAGE_KEY)).toContain('"custom-review"');

    await storage.setActivePresetId("custom-review");
    expect(DOCK_PRESETS_STORAGE_KEY).toBe("soramux.dock.presets.v1");
    expect(DOCK_ACTIVE_PRESET_STORAGE_KEY).toBe("soramux.dock.active.v1");
    expect(memory.getItem(DOCK_ACTIVE_PRESET_STORAGE_KEY)).toBe('"custom-review"');
    expect(await storage.loadActivePresetId()).toBe("custom-review");

    await storage.deletePreset("custom-review");
    expect(await storage.loadPresets()).toEqual([]);
    await storage.setActivePresetId(undefined);
    expect(await storage.loadActivePresetId()).toBeUndefined();
  });

  it("ignores built-in presets on save", async () => {
    const memory = classMemoryStorage();
    const storage = createLocalStorageWorkspaceStorage(memory);
    await storage.savePreset(loadBuiltinPreset("review"));
    expect(await storage.loadPresets()).toEqual([]);
  });

  it("treats corrupt cache entries as empty", async () => {
    const memory = classMemoryStorage();
    memory.setItem(DOCK_PRESETS_STORAGE_KEY, "not json");
    memory.setItem(DOCK_ACTIVE_PRESET_STORAGE_KEY, "{bad");
    const storage = createLocalStorageWorkspaceStorage(memory);
    expect(await storage.loadPresets()).toEqual([]);
    expect(await storage.loadActivePresetId()).toBeUndefined();
  });

  it("stores raw preset layouts captured from the live api shape", async () => {
    const memory = classMemoryStorage();
    const storage = createLocalStorageWorkspaceStorage(memory);
    // `captureWorkspaceLayout` is `api.toJSON()`; a stomped copy of a built-in
    // layout exercises the same serialized shape as the live api.
    const captured = captureWorkspaceLayout({
      toJSON: () => loadBuiltinPreset("default").layout,
    } as Parameters<typeof captureWorkspaceLayout>[0]);
    const preset = customPreset({ layout: captured });
    await storage.savePreset(preset);
    expect(await storage.loadPresets()).toEqual([preset]);
  });
});

describe("custom preset ids", () => {
  it("slugs names and avoids built-in and existing collisions", () => {
    expect(customPresetId("My Review!", [])).toBe("my-review");
    expect(customPresetId("Default", [])).toBe("default-2");
    expect(customPresetId("Review", [customPreset({ id: "review-2" })])).toBe("review-3");
    expect(customPresetId("   ", [])).toBe("workspace");
    expect(customPresetId("x".repeat(80), [])).toHaveLength(48);
  });
});

describe("applyPresetLayout", () => {
  it("forwards the serialized layout to the api", () => {
    const received: unknown[] = [];
    const api = {
      fromJSON: (layout: unknown) => {
        received.push(layout);
      },
    } as unknown as Parameters<typeof applyPresetLayout>[0];
    const preset = loadBuiltinPreset("review");
    applyPresetLayout(api, preset);
    expect(received).toEqual([preset.layout]);
  });
});
