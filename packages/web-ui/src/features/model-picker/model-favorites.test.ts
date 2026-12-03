// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  loadModelFavorites,
  MODEL_FAVORITES_STORAGE_KEY,
  saveModelFavorites,
  type StorageLike,
} from "./model-favorites";
import type { FavoriteModel } from "./model-picker-types";

function memoryStorage(initial: Record<string, string> = {}): StorageLike {
  const map = new Map(Object.entries(initial));
  return {
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => {
      map.set(key, value);
    },
  };
}

const favorite: FavoriteModel = {
  providerId: "claude_code",
  provider: AgentProvider.CLAUDE_CODE,
  profileId: "profile-an",
  modelId: "claude-opus-5.5",
  effort: "high",
  modelName: "Claude Opus 5.5",
  providerName: "Claude Code",
  profileName: "anthropic work",
  badge: "AN",
};

describe("model favorites storage", () => {
  it("round-trips favorites", () => {
    const storage = memoryStorage();
    expect(loadModelFavorites(storage)).toEqual([]);
    saveModelFavorites([favorite], storage);
    expect(loadModelFavorites(storage)).toEqual([favorite]);
  });

  it("returns an empty list for missing, corrupt, or non-array JSON", () => {
    expect(loadModelFavorites(memoryStorage())).toEqual([]);
    expect(
      loadModelFavorites(memoryStorage({ [MODEL_FAVORITES_STORAGE_KEY]: "{not-json" })),
    ).toEqual([]);
    expect(loadModelFavorites(memoryStorage({ [MODEL_FAVORITES_STORAGE_KEY]: '{"a":1}' }))).toEqual(
      [],
    );
  });

  it("skips malformed entries and fills missing presentation fields", () => {
    const loaded = loadModelFavorites(
      memoryStorage({
        [MODEL_FAVORITES_STORAGE_KEY]: JSON.stringify([
          { providerId: "codex", modelId: "gpt-5-codex", effort: "medium" },
          { providerId: "", modelId: "broken" },
          "not-an-object",
        ]),
      }),
    );
    expect(loaded).toHaveLength(1);
    expect(loaded[0]?.profileId).toBe("");
    expect(loaded[0]?.modelName).toBe("");
    expect(loaded[0]?.provider).toBe(AgentProvider.UNSPECIFIED);
  });

  it("never throws when storage is unavailable or rejects writes", () => {
    const broken: StorageLike = {
      getItem: () => {
        throw new Error("SecurityError");
      },
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    expect(loadModelFavorites(broken)).toEqual([]);
    expect(() => saveModelFavorites([favorite], broken)).not.toThrow();
    expect(loadModelFavorites(undefined)).toEqual([]);
    expect(() => saveModelFavorites([favorite], undefined)).not.toThrow();
  });
});
