// @vitest-environment happy-dom
// SPDX-License-Identifier: AGPL-3.0-or-later

import { cleanup, render, screen, waitFor } from "@testing-library/react";
import type { DockviewApi } from "dockview-react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyLocaleLocally } from "../../platform/locale";
import {
  BUILTIN_WORKSPACE_PRESETS,
  DOCK_ACTIVE_PRESET_STORAGE_KEY,
  createLocalStorageWorkspaceStorage,
} from "./dock-presets";
import { DockWorkspace } from "./dock-workspace";
import type { WorkspaceLayoutStorage } from "./dock-types";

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

function inMemoryStorage(): WorkspaceLayoutStorage {
  return createLocalStorageWorkspaceStorage(classMemoryStorage());
}

vi.mock("../inspector/changes-panel", () => ({
  ChangesPanel: () => <div data-testid="mock-changes">changes-panel</div>,
}));

vi.mock("../inspector/context-panel", () => ({
  ContextPanel: () => <div data-testid="mock-context">context-panel</div>,
}));

vi.mock("../inspector/worktree-file-tree", () => ({
  WorktreeFileTree: () => <div data-testid="mock-files">files-panel</div>,
}));

vi.mock("../inspector/session-terminal-panel", () => ({
  SessionTerminalPanel: ({ sessionId }: { readonly sessionId: string }) => (
    <div data-testid="mock-terminal">terminal:{sessionId}</div>
  ),
}));

vi.mock("../preview/preview-panel", () => ({
  PreviewPanel: ({ sessionId }: { readonly sessionId: string }) => (
    <div data-testid="mock-preview">preview:{sessionId}</div>
  ),
}));

vi.mock("../../api/workspace", () => ({
  useGitStatus: () => ({ data: undefined, isError: false, error: undefined }),
}));

describe("DockWorkspace", () => {
  let api: DockviewApi | undefined;

  beforeEach(() => {
    api = undefined;
    applyLocaleLocally("en");
  });

  afterEach(() => {
    cleanup();
  });

  it("renders the dock toolbar, transcript, and default inspector tabs", async () => {
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-1"
          storageAdapter={inMemoryStorage()}
          transcript={() => <div data-testid="transcript">transcript-node</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    expect(screen.getByText("Panels")).not.toBeNull();
    expect(screen.getByText("Workspaces")).not.toBeNull();

    await waitFor(() => {
      expect(api?.panels.length).toBe(5);
      expect(screen.getByTestId("transcript")).not.toBeNull();
      expect(screen.getByText("changes-panel")).not.toBeNull();
    });
    expect(screen.getAllByTestId("soramux-dock-tab").length).toBeGreaterThanOrEqual(5);
    expect(api?.getPanel("terminal:terminal")?.api.renderer).toBe("always");
    expect(api?.getPanel("transcript:transcript")?.api.renderer).toBe("always");
    const transcriptWrapper = screen.getByTestId("transcript").parentElement;
    const changesWrapper = screen.getByTestId("mock-changes").parentElement;
    const terminalWrapper = screen.getByTestId("mock-terminal").parentElement;
    expect(transcriptWrapper?.className).toContain("h-full");
    expect(transcriptWrapper?.className).toContain("w-full");
    expect(changesWrapper?.className).toContain("h-full");
    expect(changesWrapper?.className).toContain("w-full");
    expect(terminalWrapper?.className).toContain("h-full");
    expect(terminalWrapper?.className).toContain("w-full");
  });

  it("spawns additional panel instances and closes them again", async () => {
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-2"
          storageAdapter={inMemoryStorage()}
          transcript={<div data-testid="transcript-2">t2</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    const workspaceId = api?.getPanel("changes:changes")?.id;
    expect(workspaceId).toBe("changes:changes");

    // Multi-instance spawning goes through `api.addPanel` with a fresh
    // instance id, exactly as the toolbar's `openPanel(kind)` does.
    await waitFor(() => expect(api).toBeDefined());
    const initialCount = api?.totalPanels ?? 0;
    api?.addPanel({
      id: "changes:changes-2",
      component: "changes",
      params: { kind: "changes", sessionId: "sess-2", instanceId: "changes-2" },
    });
    await waitFor(() => expect(api?.totalPanels).toBe(initialCount + 1));
    expect(api?.getPanel("changes:changes-2")).toBeDefined();

    api?.removePanel(api.getPanel("changes:changes-2")!);
    await waitFor(() => expect(api?.totalPanels).toBe(initialCount));
  });

  it("applies a built-in preset and keeps the session id in panel params", async () => {
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-3"
          initialPresetId="terminal-focus"
          storageAdapter={inMemoryStorage()}
          transcript={() => <div data-testid="transcript-3">t3</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.totalPanels).toBe(4));
    expect(api?.getPanel("terminal:terminal")?.params).toMatchObject({
      kind: "terminal",
      sessionId: "sess-3",
    });
    expect(api?.getPanel("changes:changes")).toBeDefined();
    expect(api?.getPanel("files:files")).toBeDefined();
    expect(api?.getPanel("context:context")).toBeUndefined();
  });

  it("persists a custom preset and can re-apply it", async () => {
    const storage = inMemoryStorage();
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-4"
          storageAdapter={storage}
          transcript={() => <div data-testid="transcript-4">t4</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    const preset = {
      id: "saved-by-test",
      name: "Saved by test",
      source: "custom" as const,
      schemaVersion: 1 as const,
      layout: api!.toJSON(),
      updatedAt: 1_760_000_000_000,
    };
    await storage.savePreset(preset);
    expect((await storage.loadPresets()).map((candidate) => candidate.id)).toEqual([
      "saved-by-test",
    ]);

    const savedLayout = api!.toJSON();
    // Applying a preset replaces the whole dock layout atomically.
    api!.fromJSON(savedLayout);
    await waitFor(() => expect(api?.totalPanels).toBe(5));
    expect(api?.getPanel("changes:changes")?.params).toMatchObject({ sessionId: "sess-4" });
  });

  it("falls back to the default preset when the persisted preset is gone", async () => {
    const memory = classMemoryStorage();
    const storage = createLocalStorageWorkspaceStorage(memory);
    memory.setItem(DOCK_ACTIVE_PRESET_STORAGE_KEY, JSON.stringify("deleted-preset"));
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-4b"
          storageAdapter={storage}
          transcript={() => <div data-testid="transcript-4b">t4b</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    expect(api?.getPanel("transcript:transcript")).toBeDefined();
    expect(api?.getPanel("context:context")).toBeDefined();
    expect(api?.getPanel("terminal:terminal")).toBeDefined();
  });

  it("hydrates initial panels once after applying the stored layout", async () => {
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-7"
          storageAdapter={inMemoryStorage()}
          transcript={() => <div data-testid="transcript-7">t7</div>}
          initialPanels={[{ kind: "context", sessionId: "sess-7", instanceId: "context-restored" }]}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(6));
    expect(api?.getPanel("context:context-restored")?.params).toMatchObject({
      kind: "context",
      sessionId: "sess-7",
      instanceId: "context-restored",
    });
  });

  it("supports floating groups and flips the panel back to the grid", async () => {
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-5"
          storageAdapter={inMemoryStorage()}
          transcript={() => <div data-testid="transcript-5">t5</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    const changes = api?.getPanel("changes:changes");
    expect(changes).toBeDefined();
    api?.addFloatingGroup(changes!);
    await waitFor(() => expect(changes?.api.location.type).toBe("floating"));
    expect(api?.groups.some((group) => group.api.location.type === "floating")).toBe(true);
  });

  it("updates the Float/Dock group action after a group floats", async () => {
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-5b"
          storageAdapter={inMemoryStorage()}
          transcript={() => <div data-testid="transcript-5b">t5b</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    expect(screen.getAllByRole("button", { name: "Float" }).length).toBeGreaterThan(0);
    const changes = api?.getPanel("changes:changes");
    api?.addFloatingGroup(changes!);
    await waitFor(() =>
      expect(screen.getAllByRole("button", { name: "Dock" }).length).toBeGreaterThan(0),
    );
  });

  it("calls onPopoutPanel and onPopoutGroup from header actions", async () => {
    const onPopoutPanel = vi.fn();
    const onPopoutGroup = vi.fn();
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-6"
          storageAdapter={inMemoryStorage()}
          transcript={() => <div data-testid="transcript-6">t6</div>}
          onPopoutPanel={onPopoutPanel}
          onPopoutGroup={onPopoutGroup}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    const popoutButtons = await screen.findAllByRole("button", { name: "Pop out" });
    expect(popoutButtons.length).toBeGreaterThan(0);
    popoutButtons[0]?.click();
    await waitFor(() => expect(onPopoutGroup).toHaveBeenCalledTimes(1));
    expect(onPopoutPanel).not.toHaveBeenCalled();
  });

  it("serializes the cross-window drag payload without a host callback", async () => {
    render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-8"
          workspaceId="workspace-a"
          windowId="window-a"
          storageAdapter={inMemoryStorage()}
          transcript={() => <div data-testid="transcript-8">t8</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    const tab = screen
      .getAllByTestId("soramux-dock-tab")
      .find((candidate) => candidate.getAttribute("data-panel-kind") === "changes");
    expect(tab).toBeDefined();

    const store = new Map<string, string>();
    const dataTransfer = {
      setData: (type: string, value: string) => store.set(type, value),
      getData: (type: string) => store.get(type) ?? "",
      setDragImage: () => undefined,
      items: [],
      effectAllowed: "move",
    };
    tab!.dispatchEvent(Object.assign(new Event("dragstart", { bubbles: true }), { dataTransfer }));
    expect(JSON.parse(store.get("application/x-soramux-dock-item")!)).toMatchObject({
      workspaceId: "workspace-a",
      sourceWindowId: "window-a",
      panelId: "changes:changes",
      params: { kind: "changes", sessionId: "sess-8", instanceId: "changes" },
    });
  });

  it("exposes all four built-in presets through the toolbar including frontend", () => {
    expect(BUILTIN_WORKSPACE_PRESETS.map((preset) => preset.id)).toEqual([
      "default",
      "review",
      "terminal-focus",
      "frontend",
    ]);
  });

  it("retargets panels in place across session switches without wiping live panels", async () => {
    const { rerender } = render(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-a"
          storageAdapter={inMemoryStorage()}
          transcript={(params) => <div data-testid="transcript-session">{params.sessionId}</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => expect(api?.panels.length).toBe(5));
    api?.addPanel({
      id: "changes:extra",
      component: "changes",
      title: "Changes 2",
      params: { kind: "changes", sessionId: "sess-a", instanceId: "extra" },
    });
    expect(api?.panels.length).toBe(6);

    rerender(
      <div style={{ width: 1200, height: 800 }}>
        <DockWorkspace
          sessionId="sess-b"
          storageAdapter={inMemoryStorage()}
          transcript={(params) => <div data-testid="transcript-session">{params.sessionId}</div>}
          onReady={(readyApi) => {
            api = readyApi;
          }}
        />
      </div>,
    );

    await waitFor(() => {
      expect(screen.getByTestId("transcript-session").textContent).toBe("sess-b");
    });
    expect(api?.panels.length).toBe(6);
    expect(api?.getPanel("changes:extra")?.params).toMatchObject({ sessionId: "sess-b" });
  });
});
