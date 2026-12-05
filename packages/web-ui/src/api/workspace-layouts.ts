// SPDX-License-Identifier: AGPL-3.0-or-later

import { create, type MessageInitShape } from "@bufbuild/protobuf";
import { createClient, type Transport } from "@connectrpc/connect";
import { createQueryOptions } from "@connectrpc/connect-query";
import type { QueryClient } from "@tanstack/react-query";
import {
  WorkspaceService,
  WorkspaceLayoutChangedSchema,
  ListWorkspaceLayoutsResponseSchema,
  type ListWorkspaceLayoutsResponse,
  type WorkspaceLayoutChanged,
  type WorkspaceLayoutPreset,
} from "@soramux/proto-ts";
import {
  DOCK_ACTIVE_PRESET_STORAGE_KEY,
  DOCK_PRESETS_STORAGE_KEY,
  createLocalStorageWorkspaceStorage,
  isBuiltinPresetId,
  parseStoredWorkspacePresets,
  serializeWorkspacePresets,
  validateWorkspacePreset,
} from "../features/dock/dock-presets";
import type {
  WorkspaceLayoutStorage,
  WorkspacePreset,
  WorkspacePresetId,
} from "../features/dock/dock-types";
import { clusterTransportKey, getActiveClusterId } from "./cluster-selection";
import { queryClient as appQueryClient } from "./query-client";
import { getClusterTransport } from "./transport";

const WORKSPACE_SERVICE = "soramux.v1.WorkspaceService";
const WORKSPACE_LAYOUTS_METHOD = "ListWorkspaceLayouts";
const DEFAULT_WORKSPACE_LAYOUT_SCOPE = "global";
const DEFAULT_WORKSPACE_LAYOUT_CLIENT_KIND = "web";

export interface WorkspaceLayoutsQueryScope {
  readonly scope?: string;
  readonly clientKind?: string;
}

interface ConnectQueryMeta {
  readonly serviceName?: string;
  readonly methodName?: string;
  readonly input?: Record<string, unknown>;
  readonly transport?: string;
}

interface WorkspaceLayoutsClient {
  listWorkspaceLayouts(
    request: MessageInitShape<typeof WorkspaceService.method.listWorkspaceLayouts.input>,
  ): Promise<ListWorkspaceLayoutsResponse>;
  saveWorkspaceLayout(
    request: MessageInitShape<typeof WorkspaceService.method.saveWorkspaceLayout.input>,
  ): Promise<WorkspaceLayoutPreset>;
  deleteWorkspaceLayout(
    request: MessageInitShape<typeof WorkspaceService.method.deleteWorkspaceLayout.input>,
  ): Promise<unknown>;
}

export interface DaemonWorkspaceLayoutStorageOptions extends WorkspaceLayoutsQueryScope {
  readonly storage?: Storage;
  readonly queryClient?: QueryClient;
  readonly clusterId?: string;
  readonly transport?: Transport;
  readonly client?: WorkspaceLayoutsClient;
  readonly onSyncError?: (error: unknown) => void;
}

export interface DaemonWorkspaceLayoutStorage extends WorkspaceLayoutStorage {
  /**
   * Notifies when a daemon/cache update changes the merged preset set. The
   * storage still owns the source of truth; consumers can use this to trigger
   * an explicit reload without polling.
   */
  subscribe(listener: () => void): () => void;
  dispose(): void;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function normalizedScope(scope: string | undefined): string {
  const value = scope?.trim() ?? "";
  return value.length === 0 ? DEFAULT_WORKSPACE_LAYOUT_SCOPE : value;
}

function normalizedClientKind(clientKind: string | undefined): string {
  const value = clientKind?.trim() ?? "";
  return value.length === 0 ? DEFAULT_WORKSPACE_LAYOUT_CLIENT_KIND : value;
}

function resolveTransport(options: DaemonWorkspaceLayoutStorageOptions) {
  if (options.transport !== undefined) {
    return options.transport;
  }
  return getClusterTransport(options.clusterId ?? getActiveClusterId());
}

function createWorkspaceLayoutsClient(transport: Transport): WorkspaceLayoutsClient {
  const client = createClient(WorkspaceService, transport);
  return {
    listWorkspaceLayouts: (request) => client.listWorkspaceLayouts(request),
    saveWorkspaceLayout: (request) => client.saveWorkspaceLayout(request),
    deleteWorkspaceLayout: (request) => client.deleteWorkspaceLayout(request),
  };
}

function queryMeta(queryKey: readonly unknown[]): ConnectQueryMeta | undefined {
  const meta = queryKey[1];
  return isRecord(meta) ? (meta as ConnectQueryMeta) : undefined;
}

function isWorkspaceLayoutsQuery(queryKey: readonly unknown[]): boolean {
  const meta = queryMeta(queryKey);
  return meta?.serviceName === WORKSPACE_SERVICE && meta.methodName === WORKSPACE_LAYOUTS_METHOD;
}

function queryScope(queryKey: readonly unknown[]): {
  readonly scope: string;
  readonly clientKind: string;
} {
  const input = queryMeta(queryKey)?.input;
  return {
    scope: typeof input?.scope === "string" ? input.scope : "",
    clientKind: typeof input?.clientKind === "string" ? input.clientKind : "",
  };
}

function queryMatchesChange(queryKey: readonly unknown[], change: WorkspaceLayoutChanged): boolean {
  const scope = queryScope(queryKey);
  const changedScope = change.scope || change.preset?.scope || "";
  const changedClientKind = change.clientKind || change.preset?.clientKind || "";
  if (scope.scope.length > 0 && changedScope.length > 0 && scope.scope !== changedScope) {
    return false;
  }
  if (
    scope.clientKind.length > 0 &&
    changedClientKind.length > 0 &&
    scope.clientKind !== changedClientKind
  ) {
    return false;
  }
  return true;
}

function presetUpdatedAt(preset: WorkspacePreset): number {
  return preset.updatedAt ?? 0;
}

function mergeWorkspacePresets(
  local: readonly WorkspacePreset[],
  remote: readonly WorkspacePreset[],
): WorkspacePreset[] {
  const merged = new Map<string, WorkspacePreset>();
  for (const preset of local) {
    merged.set(preset.id, preset);
  }
  for (const preset of remote) {
    const existing = merged.get(preset.id);
    if (existing === undefined || presetUpdatedAt(preset) >= presetUpdatedAt(existing)) {
      merged.set(preset.id, preset);
    }
  }
  return [...merged.values()];
}

/**
 * Converts a daemon layout row into the `dock-react` preset shape after
 * validating both the envelope and the serialized Dockview JSON. Invalid rows
 * are ignored so one corrupt/native layout can never break the workspace.
 */
export function workspaceLayoutPresetToPreset(
  input: WorkspaceLayoutPreset,
): WorkspacePreset | undefined {
  if (input.schemaVersion !== 1 || input.presetId.length === 0) {
    return undefined;
  }
  if (isBuiltinPresetId(input.presetId)) {
    return undefined;
  }
  let layout: unknown;
  try {
    layout = JSON.parse(input.layoutJson);
  } catch {
    return undefined;
  }
  const updatedAt = Number(input.updatedUnixMs);
  return validateWorkspacePreset({
    id: input.presetId,
    name: input.name,
    source: "custom",
    schemaVersion: 1,
    layout,
    ...(Number.isFinite(updatedAt) && updatedAt > 0 ? { updatedAt } : {}),
  });
}

function dataToPresets(data: unknown): readonly WorkspacePreset[] {
  if (!isRecord(data) || !Array.isArray(data.presets)) {
    return [];
  }
  return data.presets.flatMap((preset) =>
    isRecord(preset) ? (workspaceLayoutPresetToPreset(preset as WorkspaceLayoutPreset) ?? []) : [],
  );
}

function localMirrorStorage(options: DaemonWorkspaceLayoutStorageOptions): Storage | undefined {
  if (options.storage !== undefined) {
    return options.storage;
  }
  try {
    return globalThis.localStorage;
  } catch {
    return undefined;
  }
}

function writeMirrorPresets(
  storage: Storage | undefined,
  presets: readonly WorkspacePreset[],
): void {
  if (storage === undefined) {
    return;
  }
  try {
    storage.setItem(DOCK_PRESETS_STORAGE_KEY, serializeWorkspacePresets(presets));
  } catch {
    // The mirror is best-effort; daemon persistence remains authoritative.
  }
}

function readMirrorPresets(storage: Storage | undefined): WorkspacePreset[] {
  if (storage === undefined) {
    return [];
  }
  try {
    return parseStoredWorkspacePresets(storage.getItem(DOCK_PRESETS_STORAGE_KEY));
  } catch {
    return [];
  }
}

function upsertPreset(
  presets: readonly WorkspaceLayoutPreset[],
  preset: WorkspaceLayoutPreset,
): WorkspaceLayoutPreset[] {
  const index = presets.findIndex((item) => item.presetId === preset.presetId);
  return index === -1
    ? [...presets, preset]
    : presets.map((item, itemIndex) => (itemIndex === index ? preset : item));
}

/**
 * Applies `WorkspaceLayoutChanged` to every cached `ListWorkspaceLayouts`
 * query, treating an empty event scope/client kind as "matches every filter"
 * (the daemon omits those fields on delete events).
 */
export function applyWorkspaceLayoutChange(
  client: QueryClient,
  change: WorkspaceLayoutChanged,
  clusterId?: string,
  storage: Storage | undefined = localMirrorStorage({}),
): void {
  const transportKey = clusterId === undefined ? undefined : clusterTransportKey(clusterId);
  for (const query of client.getQueryCache().findAll()) {
    if (!isWorkspaceLayoutsQuery(query.queryKey)) {
      continue;
    }
    const meta = queryMeta(query.queryKey);
    if (transportKey !== undefined && meta?.transport !== transportKey) {
      continue;
    }
    if (!queryMatchesChange(query.queryKey, change)) {
      continue;
    }
    client.setQueryData<ListWorkspaceLayoutsResponse>(query.queryKey, (previous) => {
      if (previous === undefined) {
        return previous;
      }
      if (change.deleted) {
        return {
          ...previous,
          presets: previous.presets.filter((preset) => preset.presetId !== change.presetId),
        };
      }
      const changedPreset = change.preset;
      if (changedPreset === undefined) {
        return previous;
      }
      const presets = upsertPreset(previous.presets, changedPreset);
      if (!changedPreset.isDefault) {
        return { ...previous, presets };
      }
      return {
        ...previous,
        presets: presets.map((preset) =>
          preset.presetId === changedPreset.presetId ||
          preset.scope !== changedPreset.scope ||
          preset.clientKind !== changedPreset.clientKind
            ? preset
            : { ...preset, isDefault: false },
        ),
      };
    });
  }
  mirrorWorkspaceLayoutChange(change, storage);
}

/**
 * Keeps the local zero-flicker mirror in step with live daemon changes even
 * before the next `loadPresets()` call.
 */
function mirrorWorkspaceLayoutChange(
  change: WorkspaceLayoutChanged,
  storage: Storage | undefined = localMirrorStorage({}),
): void {
  if (storage === undefined) {
    return;
  }
  const current = readMirrorPresets(storage);
  if (change.deleted) {
    writeMirrorPresets(
      storage,
      current.filter((preset) => preset.id !== change.presetId),
    );
    return;
  }
  if (change.preset === undefined) {
    return;
  }
  const preset = workspaceLayoutPresetToPreset(change.preset);
  if (preset === undefined) {
    return;
  }
  writeMirrorPresets(storage, mergeWorkspacePresets(current, [preset]));
}

export function workspaceLayoutsQueryOptions(
  options: WorkspaceLayoutsQueryScope = {},
  clusterId = getActiveClusterId(),
) {
  return createQueryOptions(
    WorkspaceService.method.listWorkspaceLayouts,
    {
      scope: normalizedScope(options.scope),
      clientKind: normalizedClientKind(options.clientKind),
    },
    { transport: getClusterTransport(clusterId) },
  );
}

/**
 * Daemon-synced `WorkspaceLayoutStorage`.
 *
 * Startup reads the local mirror first, then merges `ListWorkspaceLayouts`
 * rows after validating `layoutJson` with zod. Writes are mirrored locally
 * immediately and then persisted through `WorkspaceService`; an offline/older
 * daemon failure leaves the local mirror usable instead of breaking docking.
 */
export function createDaemonWorkspaceLayoutStorage(
  options: DaemonWorkspaceLayoutStorageOptions = {},
): DaemonWorkspaceLayoutStorage {
  const scope = normalizedScope(options.scope);
  const clientKind = normalizedClientKind(options.clientKind);
  const storage = localMirrorStorage(options);
  const mirror = createLocalStorageWorkspaceStorage(storage);
  const client = options.client ?? createWorkspaceLayoutsClient(resolveTransport(options));
  const cache = options.queryClient ?? appQueryClient;
  const clusterId = options.clusterId ?? getActiveClusterId();
  const listeners = new Set<() => void>();
  let disposed = false;

  const notify = () => {
    if (disposed) {
      return;
    }
    for (const listener of listeners) {
      listener();
    }
  };

  const syncMirrorFromQuery = (queryKey: readonly unknown[], data: unknown): void => {
    if (!isWorkspaceLayoutsQuery(queryKey)) {
      return;
    }
    const queryScopeValue = queryScope(queryKey);
    if (
      (queryScopeValue.scope.length > 0 && queryScopeValue.scope !== scope) ||
      (queryScopeValue.clientKind.length > 0 && queryScopeValue.clientKind !== clientKind)
    ) {
      return;
    }
    const presets = dataToPresets(data);
    const local = readMirrorPresets(storage);
    writeMirrorPresets(storage, mergeWorkspacePresets(local, presets));
    notify();
  };

  const unsubscribeCache = cache.getQueryCache().subscribe((event) => {
    if (!isWorkspaceLayoutsQuery(event.query.queryKey)) {
      return;
    }
    syncMirrorFromQuery(event.query.queryKey, event.query.state.data);
  });

  const syncFromDaemon = async (): Promise<readonly WorkspacePreset[]> => {
    const local = mergeWorkspacePresets(
      readMirrorPresets(storage),
      dataToPresets(
        cache.getQueryData(workspaceLayoutsQueryOptions({ scope, clientKind }, clusterId).queryKey),
      ),
    );
    try {
      const response = await client.listWorkspaceLayouts({ scope, clientKind });
      cache.setQueryData(
        workspaceLayoutsQueryOptions({ scope, clientKind }, clusterId).queryKey,
        create(ListWorkspaceLayoutsResponseSchema, { presets: response.presets }),
      );
      const remote = response.presets.flatMap(
        (preset) => workspaceLayoutPresetToPreset(preset) ?? [],
      );
      const merged = mergeWorkspacePresets(local, remote);
      writeMirrorPresets(storage, merged);
      notify();
      return merged;
    } catch (error) {
      options.onSyncError?.(error);
      return local;
    }
  };

  // Kick off one background sync from the daemon at startup. `loadPresets`
  // itself is local-only so it can return instantly and cannot feed a
  // cache-notify -> reload -> RPC loop.
  void syncFromDaemon();

  return {
    async loadPresets() {
      return readMirrorPresets(storage);
    },
    async savePreset(preset) {
      if (preset.source !== "custom") {
        return;
      }
      await mirror.savePreset(preset);
      writeMirrorPresets(storage, mergeWorkspacePresets(readMirrorPresets(storage), [preset]));
      try {
        const saved = await client.saveWorkspaceLayout({
          presetId: preset.id,
          name: preset.name,
          scope,
          clientKind,
          schemaVersion: preset.schemaVersion,
          layoutJson: JSON.stringify(preset.layout),
          isDefault: false,
        });
        const changed = create(WorkspaceLayoutChangedSchema, {
          presetId: saved.presetId,
          scope: saved.scope,
          clientKind: saved.clientKind,
          deleted: false,
          preset: saved,
        });
        applyWorkspaceLayoutChange(cache, changed, clusterId, storage);
      } catch (error) {
        options.onSyncError?.(error);
      }
      notify();
    },
    async deletePreset(presetId) {
      await mirror.deletePreset(presetId);
      writeMirrorPresets(
        storage,
        readMirrorPresets(storage).filter((preset) => preset.id !== presetId),
      );
      try {
        await client.deleteWorkspaceLayout({ presetId });
        applyWorkspaceLayoutChange(
          cache,
          create(WorkspaceLayoutChangedSchema, { presetId, deleted: true }),
          clusterId,
          storage,
        );
      } catch (error) {
        options.onSyncError?.(error);
      }
      notify();
    },
    loadActivePresetId: () => mirror.loadActivePresetId(),
    async setActivePresetId(presetId: WorkspacePresetId | undefined) {
      await mirror.setActivePresetId(presetId);
      if (presetId === undefined && storage !== undefined) {
        try {
          storage.removeItem(DOCK_ACTIVE_PRESET_STORAGE_KEY);
        } catch {
          // Best-effort mirror.
        }
      }
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    dispose() {
      disposed = true;
      listeners.clear();
      unsubscribeCache();
    },
  };
}
