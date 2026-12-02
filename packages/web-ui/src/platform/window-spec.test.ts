// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { buildWebWindowUrl, resolveWindowTarget, WINDOW_DESCRIPTORS } from "./window-spec";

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

  it("attaches fragment bearer tokens only when provided", () => {
    expect(buildWebWindowUrl("/settings/agents", undefined)).toBe("/settings/agents");
    expect(buildWebWindowUrl("/settings/agents", "")).toBe("/settings/agents");
    expect(buildWebWindowUrl("/settings/agents", "secret-123")).toBe(
      "/settings/agents#token=secret-123",
    );
  });
});
