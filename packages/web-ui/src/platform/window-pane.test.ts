// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { nextPaneState, WindowPane } from "./window-pane";

describe("WindowPane", () => {
  it("exports the embedded pane host component", () => {
    expect(typeof WindowPane).toBe("function");
  });

  it("keeps the resolved iframe target stable across initialTab changes for the same session", () => {
    const first = nextPaneState(undefined, "sess-1", "changes");
    expect(first.target.path).toBe("/inspector/sess-1/changes");

    const afterTabChange = nextPaneState(first, "sess-1", "files");
    expect(afterTabChange).toBe(first);
    expect(afterTabChange.target.path).toBe("/inspector/sess-1/changes");
  });

  it("updates the resolved iframe target when sessionId changes", () => {
    const first = nextPaneState(undefined, "sess-1", "changes");
    const second = nextPaneState(first, "sess-2", "terminal");

    expect(second).not.toBe(first);
    expect(second.sessionId).toBe("sess-2");
    expect(second.target.path).toBe("/inspector/sess-2/terminal");
  });
});
