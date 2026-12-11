// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  DockviewReact,
  themeAbyss,
  type DockviewApi,
  type DockviewDidDropEvent,
  type DockviewReadyEvent,
  type IDockviewPanelProps,
} from "dockview-react";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import ChevronDownIcon from "~icons/solar/alt-arrow-down-linear";
import PanelsIcon from "~icons/solar/widget-2-linear";
import ResetIcon from "~icons/solar/refresh-linear";
import SaveIcon from "~icons/solar/diskette-linear";
import WorkspacesIcon from "~icons/solar/layers-linear";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "../../components/ui/dropdown-menu";
import { m } from "../../paraglide/messages.js";
import {
  DOCK_PANEL_COMPONENTS,
  DockGroupHeaderActionsRenderer,
  DockPanelProvider,
  DockTabHeader,
  dockPanelIcon,
  dockPanelTitle,
} from "./dock-panel-registry";
import {
  BUILTIN_WORKSPACE_PRESETS,
  applyPresetLayout,
  buildPanelParams,
  captureWorkspaceLayout,
  customPresetId,
  findBuiltinPreset,
  localStorageWorkspaceStorage,
  materializePreset,
  workspacePresetSummaries,
} from "./dock-presets";
import {
  DOCK_ITEM_MIME,
  DEFAULT_WORKSPACE_PRESET_ID,
  USER_DOCK_PANEL_KINDS,
  dockPanelId,
  type DockDragPayload,
  type DockPanelKind,
  type DockPanelParams,
  type WorkspaceLayoutStorage,
  type WorkspacePreset,
  type WorkspacePresetId,
} from "./dock-types";

export interface DockWorkspaceProps {
  readonly sessionId: string;
  /**
   * Rendered transcript node (or factory) supplied by the host. `DockWorkspace`
   * passes the panel params so a host can render per-instance transcripts.
   */
  readonly transcript: ReactNode | ((params: DockPanelParams) => ReactNode);
  /** Wave 2 pop-out hook. Called with the popped-out panel id and owning group. */
  readonly onPopoutPanel?: (panelId: string, groupId: string) => void;
  /** Wave 2 pop-out hook for a whole tab group. */
  readonly onPopoutGroup?: (groupId: string) => void;
  /** Cross-window drop payloads (Wave 2 `PopoutManager`). */
  readonly onExternalDrop?: (payload: DockDragPayload, event: DockviewDidDropEvent) => void;
  /** Pluggable persistence; defaults to the zod-validated `localStorage` mirror. */
  readonly storageAdapter?: WorkspaceLayoutStorage;
  /** Cross-window drag identity (Wave 2). */
  readonly workspaceId?: string;
  readonly windowId?: string;
  /** Initial preset when no persisted active preset exists. */
  readonly initialPresetId?: WorkspacePresetId;
  /** Extra panels opened after the preset is applied (pop-out hydration etc.). */
  readonly initialPanels?: readonly DockPanelParams[];
  readonly className?: string;
  readonly onReady?: (api: DockviewApi) => void;
}

type DockPanelComponent = (props: IDockviewPanelProps<Record<string, unknown>>) => ReactNode;

const COMPONENTS = DOCK_PANEL_COMPONENTS as unknown as Record<string, DockPanelComponent>;

function transcriptRenderer(
  transcript: DockWorkspaceProps["transcript"],
): (params: DockPanelParams) => ReactNode {
  return typeof transcript === "function"
    ? (transcript as (params: DockPanelParams) => ReactNode)
    : () => transcript;
}

/**
 * Adobe-style in-window dock workspace: arbitrary nested splits and tab merges
 * on every panel (including `transcript`), in-window floating groups, panel
 * reopen / multi-instance spawning, and named workspace presets.
 */
export function DockWorkspace(props: DockWorkspaceProps) {
  const apiRef = useRef<DockviewApi | undefined>(undefined);
  const [customPresets, setCustomPresets] = useState<readonly WorkspacePreset[]>([]);
  const [activePresetId, setActivePresetId] = useState<WorkspacePresetId | undefined>(undefined);
  const [ready, setReady] = useState(false);
  const [saveOpen, setSaveOpen] = useState(false);
  const storage = props.storageAdapter ?? localStorageWorkspaceStorage;
  const { sessionId } = props;
  const onExternalDrop = props.onExternalDrop;
  const onReady = props.onReady;
  const initialPresetId = props.initialPresetId;
  const initialPanels = props.initialPanels;
  const initialPanelsAppliedRef = useRef(false);
  const initialLayoutAppliedRef = useRef(false);

  const renderContext = useMemo(
    () => ({
      transcript: transcriptRenderer(props.transcript),
      ...(props.onPopoutPanel === undefined ? {} : { onPopoutPanel: props.onPopoutPanel }),
      ...(props.onPopoutGroup === undefined ? {} : { onPopoutGroup: props.onPopoutGroup }),
      ...(props.workspaceId === undefined ? {} : { workspaceId: props.workspaceId }),
      ...(props.windowId === undefined ? {} : { windowId: props.windowId }),
    }),
    [props.transcript, props.onPopoutPanel, props.onPopoutGroup, props.workspaceId, props.windowId],
  );

  const applyPreset = useCallback(
    (preset: WorkspacePreset) => {
      const api = apiRef.current;
      if (api === undefined) {
        return;
      }
      applyPresetLayout(api, materializePreset(preset, sessionId));
      setActivePresetId(preset.id);
      void storage.setActivePresetId(preset.id);
    },
    [sessionId, storage],
  );

  useEffect(() => {
    let disposed = false;
    void (async () => {
      const [loaded, storedActiveId] = await Promise.all([
        storage.loadPresets(),
        storage.loadActivePresetId(),
      ]);
      if (disposed) {
        return;
      }
      setCustomPresets(loaded);
      setActivePresetId(storedActiveId ?? initialPresetId ?? DEFAULT_WORKSPACE_PRESET_ID);
    })();
    return () => {
      disposed = true;
    };
  }, [storage, initialPresetId]);

  const handleReady = useCallback(
    (event: DockviewReadyEvent) => {
      apiRef.current = event.api;
      event.api.onDidDrop((drop) => handleExternalDrop(drop, onExternalDrop));
      setReady(true);
      onReady?.(event.api);
    },
    [onExternalDrop, onReady],
  );

  // Apply the active preset once when persistence first resolves and Dockview is ready.
  // Subsequent preset list updates (e.g. daemon sync) must not wipe live unsaved drags.
  useEffect(() => {
    if (!ready || activePresetId === undefined || initialLayoutAppliedRef.current) {
      return;
    }
    initialLayoutAppliedRef.current = true;
    const preset =
      findBuiltinPreset(activePresetId) ??
      customPresets.find((candidate) => candidate.id === activePresetId);
    applyPreset(
      preset ?? findBuiltinPreset(DEFAULT_WORKSPACE_PRESET_ID) ?? BUILTIN_WORKSPACE_PRESETS[0]!,
    );
  }, [ready, activePresetId, customPresets, applyPreset]);

  // Hydrate extra panels (pop-out returns, restored session panels) once after
  // the preset has populated the grid. They join the active group as tabs so a
  // pop-out never reopens into a lone floating group.
  useEffect(() => {
    if (!ready || activePresetId === undefined || initialPanelsAppliedRef.current) {
      return;
    }
    const api = apiRef.current;
    if (api === undefined) {
      return;
    }
    initialPanelsAppliedRef.current = true;
    for (const params of initialPanels ?? []) {
      openDockPanel(api, params);
    }
  }, [ready, activePresetId, initialPanels]);

  // Retarget panels in place on session switches so the user's live splits and
  // floating groups stay intact without tearing down or re-deserializing the grid.
  const previousSessionRef = useRef(sessionId);
  useEffect(() => {
    if (previousSessionRef.current === sessionId) {
      return;
    }
    previousSessionRef.current = sessionId;
    const api = apiRef.current;
    if (api === undefined) {
      return;
    }
    for (const dockPanel of api.panels) {
      const params = dockPanel.params as DockPanelParams | undefined;
      if (
        params !== undefined &&
        params.followActiveSession !== false &&
        params.sessionId !== sessionId
      ) {
        dockPanel.api.updateParameters({ ...params, sessionId });
      }
    }
  }, [sessionId]);

  const openPanel = useCallback(
    (kind: DockPanelKind) => {
      const api = apiRef.current;
      if (api === undefined) {
        return;
      }
      openDockPanel(
        api,
        buildPanelParams(kind, sessionId, { instanceId: nextInstanceId(api, kind) }),
      );
    },
    [sessionId],
  );

  const handleSave = useCallback(
    async (name: string) => {
      const api = apiRef.current;
      if (api === undefined) {
        return;
      }
      const trimmed = name.trim();
      const preset: WorkspacePreset = {
        id: customPresetId(trimmed, customPresets),
        name: trimmed.length > 0 ? trimmed : m.dock_workspace_default_name(),
        source: "custom",
        schemaVersion: 1,
        layout: captureWorkspaceLayout(api),
        updatedAt: Date.now(),
      };
      await storage.savePreset(preset);
      setCustomPresets(await storage.loadPresets());
      setActivePresetId(preset.id);
      await storage.setActivePresetId(preset.id);
      setSaveOpen(false);
    },
    [customPresets, storage],
  );

  const handleReset = useCallback(() => {
    applyPreset(findBuiltinPreset(DEFAULT_WORKSPACE_PRESET_ID) ?? BUILTIN_WORKSPACE_PRESETS[0]!);
  }, [applyPreset]);

  const applyPresetId = useCallback(
    (presetId: WorkspacePresetId) => {
      const preset =
        findBuiltinPreset(presetId) ?? customPresets.find((candidate) => candidate.id === presetId);
      if (preset !== undefined) {
        applyPreset(preset);
      }
    },
    [applyPreset, customPresets],
  );

  return (
    <DockPanelProvider context={renderContext}>
      <div
        className={cn(
          "flex h-full min-h-0 w-full flex-col overflow-hidden bg-background",
          props.className,
        )}
        data-dock-workspace=""
      >
        <DockToolbar
          presets={workspacePresetSummaries(customPresets)}
          activePresetId={activePresetId}
          onOpenPanel={openPanel}
          onApplyPreset={applyPresetId}
          onSave={() => setSaveOpen(true)}
          onReset={handleReset}
        />
        {saveOpen ? (
          <SavePresetBar
            initialName={m.dock_workspace_default_name()}
            onCancel={() => setSaveOpen(false)}
            onSave={(name) => void handleSave(name)}
          />
        ) : null}
        <div className="relative flex min-h-0 w-full flex-1 flex-col overflow-hidden">
          <DockviewReact
            components={COMPONENTS}
            defaultTabComponent={DockTabHeader}
            rightHeaderActionsComponent={DockGroupHeaderActionsRenderer}
            onReady={handleReady}
            theme={themeAbyss}
            className="soramux-dockview"
            dndStrategy="auto"
            floatingGroupDragHandle="titlebar"
            defaultRenderer="onlyWhenVisible"
            closeEmptyGroups
          />
        </div>
      </div>
    </DockPanelProvider>
  );
}

function openDockPanel(api: DockviewApi, params: DockPanelParams): void {
  const panelId = dockPanelId(params.kind, params.instanceId);
  const existing = api.getPanel(panelId);
  if (existing !== undefined) {
    existing.api.setActive();
    return;
  }
  api.addPanel({
    id: panelId,
    component: params.kind,
    title: dockPanelTitle(params.kind),
    params,
    ...(params.kind === "terminal" || params.kind === "transcript"
      ? { renderer: "always" as const }
      : {}),
  });
}

function nextInstanceId(api: DockviewApi, kind: DockPanelKind): string {
  if (api.getPanel(dockPanelId(kind, kind)) === undefined) {
    return kind;
  }
  let index = 2;
  while (api.getPanel(dockPanelId(kind, `${kind}-${index}`)) !== undefined) {
    index += 1;
  }
  return `${kind}-${index}`;
}

function handleExternalDrop(
  event: DockviewDidDropEvent,
  onExternalDrop: DockWorkspaceProps["onExternalDrop"],
): void {
  if (onExternalDrop === undefined) {
    return;
  }
  const nativeEvent = event.nativeEvent;
  if (!(nativeEvent instanceof DragEvent)) {
    return;
  }
  const raw = nativeEvent.dataTransfer?.getData(DOCK_ITEM_MIME);
  if (raw === undefined || raw.length === 0) {
    return;
  }
  let payload: DockDragPayload;
  try {
    payload = JSON.parse(raw) as DockDragPayload;
  } catch {
    return;
  }
  onExternalDrop(payload, event);
}

function presetDisplayName(id: string, fallback: string): string {
  switch (id) {
    case "default":
      return m.dock_preset_default();
    case "review":
      return m.dock_preset_review();
    case "terminal-focus":
      return m.dock_preset_terminal_focus();
    case "frontend":
      return m.spec03_preset_frontend();
    default:
      return fallback;
  }
}

function DockToolbar({
  presets,
  activePresetId,
  onOpenPanel,
  onApplyPreset,
  onSave,
  onReset,
}: {
  readonly presets: readonly {
    readonly id: string;
    readonly name: string;
    readonly source: string;
  }[];
  readonly activePresetId: WorkspacePresetId | undefined;
  readonly onOpenPanel: (kind: DockPanelKind) => void;
  readonly onApplyPreset: (presetId: WorkspacePresetId) => void;
  readonly onSave: () => void;
  readonly onReset: () => void;
}) {
  const builtin = presets.filter((preset) => preset.source === "builtin");
  const custom = presets.filter((preset) => preset.source === "custom");
  return (
    <div className="flex h-8 shrink-0 items-center gap-1 bg-side px-2">
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="xs" className="gap-1 text-tx2">
            <PanelsIcon className="size-3.5" />
            {m.dock_panels()}
            <ChevronDownIcon className="size-3" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="min-w-40">
          {USER_DOCK_PANEL_KINDS.map((kind) => {
            const Icon = dockPanelIcon(kind);
            return (
              <DropdownMenuItem key={kind} onSelect={() => onOpenPanel(kind)}>
                <Icon className="size-3.5" />
                {dockPanelTitle(kind)}
              </DropdownMenuItem>
            );
          })}
        </DropdownMenuContent>
      </DropdownMenu>
      <DropdownMenu>
        <DropdownMenuTrigger asChild>
          <Button variant="ghost" size="xs" className="gap-1 text-tx2">
            <WorkspacesIcon className="size-3.5" />
            {m.dock_workspaces()}
            <ChevronDownIcon className="size-3" />
          </Button>
        </DropdownMenuTrigger>
        <DropdownMenuContent align="start" className="min-w-44">
          <DropdownMenuLabel>{m.dock_workspace_builtin()}</DropdownMenuLabel>
          {builtin.map((preset) => (
            <DropdownMenuItem
              key={preset.id}
              data-active={activePresetId === preset.id}
              onSelect={() => onApplyPreset(preset.id)}
            >
              {presetDisplayName(preset.id, preset.name)}
            </DropdownMenuItem>
          ))}
          {custom.length > 0 ? (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuLabel>{m.dock_workspace_custom()}</DropdownMenuLabel>
              {custom.map((preset) => (
                <DropdownMenuItem
                  key={preset.id}
                  data-active={activePresetId === preset.id}
                  onSelect={() => onApplyPreset(preset.id)}
                >
                  {preset.name}
                </DropdownMenuItem>
              ))}
            </>
          ) : null}
          <DropdownMenuSeparator />
          <DropdownMenuItem onSelect={onSave}>
            <SaveIcon className="size-3.5" />
            {m.dock_workspace_save()}
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={onReset}>
            <ResetIcon className="size-3.5" />
            {m.dock_workspace_reset()}
          </DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    </div>
  );
}

function SavePresetBar({
  initialName,
  onSave,
  onCancel,
}: {
  readonly initialName: string;
  readonly onSave: (name: string) => void;
  readonly onCancel: () => void;
}) {
  const [name, setName] = useState(initialName);
  return (
    <form
      className="flex h-9 shrink-0 items-center gap-2 bg-s1 px-2"
      onSubmit={(event) => {
        event.preventDefault();
        onSave(name);
      }}
    >
      <input
        autoFocus
        value={name}
        onChange={(event) => setName(event.target.value)}
        aria-label={m.dock_workspace_name_aria()}
        className="h-6 min-w-0 flex-1 bg-s2 px-2 text-xs text-foreground outline-none focus-visible:ring-2 focus-visible:ring-ring"
      />
      <Button size="xs" type="submit">
        {m.dock_workspace_save()}
      </Button>
      <Button size="xs" variant="ghost" type="button" onClick={onCancel}>
        {m.common_cancel()}
      </Button>
    </form>
  );
}
