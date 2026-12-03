// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
  HIDDEN_MODELS_STORAGE_KEY,
  hiddenModelKey,
  loadHiddenModels,
  saveHiddenModels,
  setModelsHidden,
} from "./model-visibility";

function memoryStorage(initial?: string) {
  const data = new Map<string, string>();
  if (initial !== undefined) {
    data.set(HIDDEN_MODELS_STORAGE_KEY, initial);
  }
  return {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
}

describe("model visibility", () => {
  it("round-trips hidden keys and tolerates corrupt storage", () => {
    const storage = memoryStorage();
    const key = hiddenModelKey("codex", "p1", "gpt");
    saveHiddenModels(new Set([key]), storage);
    expect(loadHiddenModels(storage).has(key)).toBe(true);
    expect(loadHiddenModels(memoryStorage("{not json")).size).toBe(0);
    expect(loadHiddenModels(memoryStorage('{"a":1}')).size).toBe(0);
  });

  it("hides and shows keys without mutating the input", () => {
    const base = new Set(["a"]);
    const hidden = setModelsHidden(base, ["b", "c"], true);
    expect([...hidden].sort()).toEqual(["a", "b", "c"]);
    expect([...setModelsHidden(hidden, ["a", "b"], false)]).toEqual(["c"]);
    expect([...base]).toEqual(["a"]);
  });
});
