// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { QueryClient } from "@tanstack/react-query";
import {
  DaemonEventSchema,
  ListWorkspaceLayoutsResponseSchema,
  WorkspaceLayoutChangedSchema,
  WorkspaceLayoutPresetSchema,
  type WorkspaceLayoutPreset,
} from "@soramux/proto-ts";
import { describe, expect, it, vi } from "vitest";
import {
  BUILTIN_WORKSPACE_PRESETS,
  DOCK_PRESETS_STORAGE_KEY,
  serializeWorkspacePresets,
} from "../features/dock/dock-presets";
import type { WorkspacePreset } from "../features/dock/dock-types";
import { LOCAL_CLUSTER_ID, clusterTransportKey } from "./cluster-selection";
import { patchQueryCache } from "./event-stream";
import {
  applyWorkspaceLayoutChange,
  createDaemonWorkspaceLayoutStorage,
  workspaceLayoutsQueryOptions,
  workspaceLayoutPresetToPreset,
} from "./workspace-layouts";

function memoryStorage(): Storage {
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

function presetRow(preset: WorkspacePreset): WorkspaceLayoutPreset {
  return create(WorkspaceLayoutPresetSchema, {
    presetId: preset.id,
    name: preset.name,
    scope: "global",
    clientKind: "web",
    schemaVersion: 1,
    layoutJson: JSON.stringify(preset.layout),
    updatedUnixMs: BigInt(preset.updatedAt ?? 0),
  });
}

describe("workspace layout preset conversion", () => {
  it("validates layout JSON and maps daemon rows to custom presets", () => {
    const preset = customPreset();
    expect(workspaceLayoutPresetToPreset(presetRow(preset))).toEqual(preset);
  });

  it("rejects built-ins, future schema versions, and corrupt JSON", () => {
    expect(
      workspaceLayoutPresetToPreset(presetRow(customPreset({ id: "default" }))),
    ).toBeUndefined();
    expect(
      workspaceLayoutPresetToPreset(
        create(WorkspaceLayoutPresetSchema, { ...presetRow(customPreset()), schemaVersion: 2 }),
      ),
    ).toBeUndefined();
    expect(
      workspaceLayoutPresetToPreset(
        create(WorkspaceLayoutPresetSchema, { ...presetRow(customPreset()), layoutJson: "{" }),
      ),
    ).toBeUndefined();
  });
});

describe("applyWorkspaceLayoutChange", () => {
  it("upserts and removes presets in matching cached list queries", () => {
    const client = new QueryClient();
    const storage = memoryStorage();
    const allKey = workspaceLayoutsQueryOptions({ scope: "", clientKind: "" }).queryKey;
    const webKey = workspaceLayoutsQueryOptions({ scope: "global", clientKind: "web" }).queryKey;
    const nativeKey = workspaceLayoutsQueryOptions({
      scope: "global",
      clientKind: "native",
    }).queryKey;
    client.setQueryData(
      allKey,
      create(ListWorkspaceLayoutsResponseSchema, {
        presets: [presetRow(customPreset())],
      }),
    );
    client.setQueryData(webKey, create(ListWorkspaceLayoutsResponseSchema, { presets: [] }));
    client.setQueryData(nativeKey, create(ListWorkspaceLayoutsResponseSchema, { presets: [] }));

    const saved = presetRow(customPreset({ id: "review-2", name: "Second review" }));
    patchQueryCache(
      client,
      create(DaemonEventSchema, {
        seq: 1n,
        payload: {
          case: "workspaceLayoutChanged",
          value: create(WorkspaceLayoutChangedSchema, {
            presetId: saved.presetId,
            scope: saved.scope,
            clientKind: saved.clientKind,
            deleted: false,
            preset: saved,
          }),
        },
      }),
    );
    expect(
      client
        .getQueryData<{ presets: WorkspaceLayoutPreset[] }>(webKey)
        ?.presets.map((row) => row.presetId),
    ).toEqual(["review-2"]);
    expect(
      client.getQueryData<{ presets: WorkspaceLayoutPreset[] }>(nativeKey)?.presets,
    ).toHaveLength(0);

    applyWorkspaceLayoutChange(
      client,
      create(WorkspaceLayoutChangedSchema, { presetId: "review-2", deleted: true }),
      undefined,
      storage,
    );
    expect(client.getQueryData<{ presets: WorkspaceLayoutPreset[] }>(allKey)?.presets).toHaveLength(
      0,
    );
    expect(client.getQueryData<{ presets: WorkspaceLayoutPreset[] }>(webKey)?.presets).toHaveLength(
      0,
    );
  });
});

describe("createDaemonWorkspaceLayoutStorage", () => {
  it("returns the local mirror immediately when the daemon is unavailable", async () => {
    const storage = memoryStorage();
    const local = customPreset();
    storage.setItem(DOCK_PRESETS_STORAGE_KEY, serializeWorkspacePresets([local]));
    const client = {
      listWorkspaceLayouts: vi.fn(async () => {
        throw new Error("offline");
      }),
      saveWorkspaceLayout: vi.fn(),
      deleteWorkspaceLayout: vi.fn(),
    };
    const layoutStorage = createDaemonWorkspaceLayoutStorage({
      storage,
      queryClient: new QueryClient(),
      client,
      onSyncError: vi.fn(),
    });
    expect(await layoutStorage.loadPresets()).toEqual([local]);
    await vi.waitFor(() =>
      expect(storage.getItem(DOCK_PRESETS_STORAGE_KEY)).toEqual(serializeWorkspacePresets([local])),
    );
    expect(client.listWorkspaceLayouts).toHaveBeenCalledOnce();
    layoutStorage.dispose();
  });

  it("merges remote presets over the mirror and writes them back", async () => {
    const storage = memoryStorage();
    const local = customPreset({ name: "Local name", updatedAt: 1_700_000_000_000 });
    const remote = customPreset({ name: "Daemon name", updatedAt: 1_760_000_000_000 });
    storage.setItem(DOCK_PRESETS_STORAGE_KEY, serializeWorkspacePresets([local]));
    const client = {
      listWorkspaceLayouts: vi.fn(async () =>
        create(ListWorkspaceLayoutsResponseSchema, { presets: [presetRow(remote)] }),
      ),
      saveWorkspaceLayout: vi.fn(),
      deleteWorkspaceLayout: vi.fn(),
    };
    const layoutStorage = createDaemonWorkspaceLayoutStorage({
      storage,
      queryClient: new QueryClient(),
      client,
    });
    expect(await layoutStorage.loadPresets()).toEqual([local]);
    await vi.waitFor(() =>
      expect(storage.getItem(DOCK_PRESETS_STORAGE_KEY)).toContain("Daemon name"),
    );
    layoutStorage.dispose();
  });

  it("syncs the daemon list into the mirror after an instant local startup read", async () => {
    const storage = memoryStorage();
    const remote = customPreset({ name: "Daemon only" });
    const client = {
      listWorkspaceLayouts: vi.fn(async () =>
        create(ListWorkspaceLayoutsResponseSchema, { presets: [presetRow(remote)] }),
      ),
      saveWorkspaceLayout: vi.fn(),
      deleteWorkspaceLayout: vi.fn(),
    };
    const layoutStorage = createDaemonWorkspaceLayoutStorage({
      storage,
      queryClient: new QueryClient(),
      client,
    });
    expect(await layoutStorage.loadPresets()).toEqual([]);
    await vi.waitFor(() =>
      expect(storage.getItem(DOCK_PRESETS_STORAGE_KEY)).toContain("Daemon only"),
    );
    layoutStorage.dispose();
  });

  it("saves locally first, then mirrors the daemon response into the cache", async () => {
    const storage = memoryStorage();
    const queryClient = new QueryClient();
    const preset = customPreset({ id: "new-layout", name: "New layout" });
    const saved = presetRow(preset);
    const client = {
      listWorkspaceLayouts: vi.fn(async () => create(ListWorkspaceLayoutsResponseSchema)),
      saveWorkspaceLayout: vi.fn(async () => saved),
      deleteWorkspaceLayout: vi.fn(async () => ({})),
    };
    const layoutStorage = createDaemonWorkspaceLayoutStorage({
      storage,
      queryClient,
      client,
    });
    await layoutStorage.savePreset(preset);
    expect(client.saveWorkspaceLayout).toHaveBeenCalledWith(
      expect.objectContaining({
        presetId: "new-layout",
        name: "New layout",
        scope: "global",
        clientKind: "web",
        schemaVersion: 1,
      }),
    );
    expect(await layoutStorage.loadPresets()).toEqual([preset]);
    layoutStorage.dispose();
  });

  it("falls back to the local mirror when the save/delete RPC fails", async () => {
    const storage = memoryStorage();
    const preset = customPreset({ id: "offline-layout" });
    const client = {
      listWorkspaceLayouts: vi.fn(async () => create(ListWorkspaceLayoutsResponseSchema)),
      saveWorkspaceLayout: vi.fn(async () => {
        throw new Error("offline");
      }),
      deleteWorkspaceLayout: vi.fn(async () => {
        throw new Error("offline");
      }),
    };
    const layoutStorage = createDaemonWorkspaceLayoutStorage({
      storage,
      queryClient: new QueryClient(),
      client,
    });
    await layoutStorage.savePreset(preset);
    expect(await layoutStorage.loadPresets()).toEqual([preset]);
    await layoutStorage.deletePreset(preset.id);
    expect(await layoutStorage.loadPresets()).toEqual([]);
    layoutStorage.dispose();
  });

  it("tracks the active preset id in the local mirror only", async () => {
    const storage = memoryStorage();
    const layoutStorage = createDaemonWorkspaceLayoutStorage({
      storage,
      queryClient: new QueryClient(),
      client: {
        listWorkspaceLayouts: vi.fn(),
        saveWorkspaceLayout: vi.fn(),
        deleteWorkspaceLayout: vi.fn(),
      },
    });
    await layoutStorage.setActivePresetId("review");
    expect(await layoutStorage.loadActivePresetId()).toBe("review");
    await layoutStorage.setActivePresetId(undefined);
    expect(await layoutStorage.loadActivePresetId()).toBeUndefined();
    layoutStorage.dispose();
  });

  it("notifies subscribers when its daemon list cache changes", async () => {
    const queryClient = new QueryClient();
    const storage = memoryStorage();
    const transport = workspaceLayoutsQueryOptions(
      { scope: "global", clientKind: "web" },
      LOCAL_CLUSTER_ID,
    ).queryKey[1]?.transport;
    expect(transport).toBe(clusterTransportKey(LOCAL_CLUSTER_ID));
    const layoutStorage = createDaemonWorkspaceLayoutStorage({
      storage: memoryStorage(),
      queryClient,
      client: {
        listWorkspaceLayouts: vi.fn(),
        saveWorkspaceLayout: vi.fn(),
        deleteWorkspaceLayout: vi.fn(),
      },
    });
    const listener = vi.fn();
    layoutStorage.subscribe(listener);
    applyWorkspaceLayoutChange(
      queryClient,
      create(WorkspaceLayoutChangedSchema, {
        presetId: "remote-layout",
        scope: "global",
        clientKind: "web",
        deleted: false,
        preset: presetRow(customPreset({ id: "remote-layout" })),
      }),
      undefined,
      storage,
    );
    queryClient.setQueryData(
      workspaceLayoutsQueryOptions({ scope: "global", clientKind: "web" }, LOCAL_CLUSTER_ID)
        .queryKey,
      create(ListWorkspaceLayoutsResponseSchema, {
        presets: [presetRow(customPreset({ id: "remote-layout" }))],
      }),
    );
    expect(listener).toHaveBeenCalled();
    layoutStorage.dispose();
  });
});
