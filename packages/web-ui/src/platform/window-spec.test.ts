// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
  buildInspectorPath,
  buildWebWindowUrl,
  DEFAULT_INSPECTOR_TAB,
  resolveInspectorTarget,
  resolveWindowTarget,
  WINDOW_DESCRIPTORS,
} from "./window-spec";

describe("window-spec", () => {
  it("resolves default settings target when no path or title is provided", () => {
    expect(resolveWindowTarget({ kind: "settings" })).toEqual({
      kind: "settings",
      path: "/settings",
      title: WINDOW_DESCRIPTORS.settings.title,
      description: WINDOW_DESCRIPTORS.settings.description,
    });
  });

  it("preserves explicit settings sub-routes and custom title", () => {
    expect(
      resolveWindowTarget({
        kind: "settings",
        path: "/settings/peers",
        title: "Federated Peers",
      }),
    ).toEqual({
      kind: "settings",
      path: "/settings/peers",
      title: "Federated Peers",
      description: WINDOW_DESCRIPTORS.settings.description,
    });
  });

  it("declares embedded pane presentation for inspector and dialog for settings", () => {
    expect(WINDOW_DESCRIPTORS.main.presentation).toBe("standalone");
    expect(WINDOW_DESCRIPTORS.settings.presentation).toBe("dialog");
    expect(WINDOW_DESCRIPTORS.inspector.presentation).toBe("pane");
    expect(WINDOW_DESCRIPTORS.inspector.defaultPath).toBe("/inspector");
  });

  it("builds inspector paths with default tab and URL-encodes session ids", () => {
    expect(DEFAULT_INSPECTOR_TAB).toBe("changes");
    expect(buildInspectorPath("sess-42")).toBe("/inspector/sess-42/changes");
    expect(buildInspectorPath("sess-42", "files")).toBe("/inspector/sess-42/files");
    expect(buildInspectorPath("  sess/a b  ", "terminal")).toBe("/inspector/sess%2Fa%20b/terminal");
  });

  it("resolves inspector targets for embedded pane hosting", () => {
    expect(resolveInspectorTarget("sess-7", "context")).toEqual({
      kind: "inspector",
      sessionId: "sess-7",
      path: "/inspector/sess-7/context",
      title: WINDOW_DESCRIPTORS.inspector.title,
      description: WINDOW_DESCRIPTORS.inspector.description,
    });
  });

  it("attaches fragment bearer tokens only when provided", () => {
    expect(buildWebWindowUrl("/settings/agents", undefined)).toBe("/settings/agents");
    expect(buildWebWindowUrl("/settings/agents", "")).toBe("/settings/agents");
    expect(buildWebWindowUrl("/settings/agents", "secret-123")).toBe(
      "/settings/agents#token=secret-123",
    );
    expect(buildWebWindowUrl(buildInspectorPath("sess-1", "changes"), "secret-123")).toBe(
      "/inspector/sess-1/changes#token=secret-123",
    );
  });
});
