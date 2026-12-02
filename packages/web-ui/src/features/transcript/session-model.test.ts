// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { describeSessionModel } from "./session-model";

const capability = {
  models: [{ id: "opus", name: "Opus 5.5", description: "" }],
  efforts: [{ id: "high", name: "High", description: "" }],
  supportsLiveModelSwitch: true,
} as unknown as Parameters<typeof describeSessionModel>[1];

describe("describeSessionModel", () => {
  it("maps ids to display names and allows switching", () => {
    expect(describeSessionModel({ modelId: "opus", reasoningEffort: "high" }, capability)).toEqual({
      modelName: "Opus 5.5",
      effortName: "High",
      switchable: true,
    });
  });

  it("falls back to raw ids not in the catalog", () => {
    const chip = describeSessionModel({ modelId: "custom-1", reasoningEffort: "" }, capability);
    expect(chip.modelName).toBe("custom-1");
    expect(chip.effortName).toBeUndefined();
  });

  it("is read-only without a capability or live-switch support", () => {
    expect(describeSessionModel({ modelId: "", reasoningEffort: "" }, undefined).switchable).toBe(
      false,
    );
    const noLive = { ...capability, supportsLiveModelSwitch: false } as typeof capability;
    expect(describeSessionModel({ modelId: "opus", reasoningEffort: "" }, noLive).switchable).toBe(
      false,
    );
  });
});
