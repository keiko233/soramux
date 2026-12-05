// SPDX-License-Identifier: AGPL-3.0-or-later

import { afterEach, describe, expect, it } from "vitest";
import { applyLocaleLocally } from "./locale";
import {
  buildInspectorPath,
  buildPopoutWindowPath,
  buildWebWindowUrl,
  DEFAULT_INSPECTOR_TAB,
  resolveInspectorTarget,
  resolveWindowTarget,
  WINDOW_DESCRIPTORS,
} from "./window-spec";

describe("window-spec", () => {
  afterEach(() => {
    applyLocaleLocally("en");
  });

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
    expect(WINDOW_DESCRIPTORS.popout.presentation).toBe("standalone");
    expect(WINDOW_DESCRIPTORS.inspector.defaultPath).toBe("/inspector");
    expect(WINDOW_DESCRIPTORS.popout.defaultPath).toBe("/window");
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

  it("re-resolves default titles and descriptions after a locale switch", () => {
    const settings = resolveWindowTarget({ kind: "settings" });
    const inspector = resolveInspectorTarget("sess-7");
    expect(settings.title).toBe("Settings");
    expect(inspector.title).toBe("Session Inspector");

    applyLocaleLocally("zh");
    expect(settings.title).toBe("设置");
    expect(settings.description).toBe(WINDOW_DESCRIPTORS.settings.description);
    expect(settings.description).toContain("集群");
    expect(inspector.title).toBe("会话检查器");
    expect(inspector.description.length).toBeGreaterThan(0);
  });

  it("keeps an explicit custom title across locale switches", () => {
    const target = resolveWindowTarget({
      kind: "settings",
      path: "/settings/peers",
      title: "Federated Peers",
    });
    applyLocaleLocally("zh");
    expect(target.title).toBe("Federated Peers");
    expect(target.description).toBe(WINDOW_DESCRIPTORS.settings.description);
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

  it("builds clean, encoded pop-out paths without bearer token fragments", () => {
    expect(buildPopoutWindowPath("popout-1")).toBe("/window/popout-1");
    expect(buildPopoutWindowPath("popout/a b")).toBe("/window/popout%2Fa%20b");
    expect(buildPopoutWindowPath("popout-1")).not.toContain("#token=");
  });
});
