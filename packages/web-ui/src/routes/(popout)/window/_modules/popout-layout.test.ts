// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import type { DockPanelParams } from "../../../../features/dock/dock-types";
import { createPopoutLayoutStorage } from "./popout-layout";

const panes: readonly DockPanelParams[] = [
  {
    kind: "changes",
    sessionId: "session-1",
    instanceId: "changes",
    followActiveSession: true,
  },
  {
    kind: "terminal",
    sessionId: "session-1",
    instanceId: "terminal-2",
  },
];

describe("createPopoutLayoutStorage", () => {
  it("exposes exactly the transferred panels as the active in-memory preset", async () => {
    const layout = createPopoutLayoutStorage("popout-1", panes);
    await expect(layout.storage.loadActivePresetId()).resolves.toBe(layout.presetId);
    const presets = await layout.storage.loadPresets();
    expect(presets).toHaveLength(1);
    expect(Object.keys(presets[0]?.layout.panels ?? {})).toEqual([
      "changes:changes",
      "terminal:terminal-2",
    ]);
    expect(presets[0]?.layout.panels["terminal:terminal-2"]?.renderer).toBe("always");
    expect(presets[0]?.layout.grid.root).toMatchObject({
      type: "leaf",
      data: { activeView: "changes:changes" },
    });
  });

  it("retains pop-out edits for the session but never persists them", async () => {
    const layout = createPopoutLayoutStorage("popout-2", panes);
    await layout.storage.savePreset({
      ...(await layout.storage.loadPresets())[0]!,
      name: "Edited",
    });
    expect((await layout.storage.loadPresets())[0]?.name).toBe("Pop-out");
    await layout.storage.setActivePresetId("other");
    await expect(layout.storage.loadActivePresetId()).resolves.toBe(layout.presetId);
  });
});
