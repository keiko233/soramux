// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  compactModelName,
  deriveModelShortName,
  deriveShortBadge,
  favoriteKey,
  filterModels,
  findModel,
  isFavorite,
  resolveModelEffort,
  shouldShowBadge,
  toggleFavorite,
} from "./model-picker-logic";
import type { FavoriteModel, ModelListEntry } from "./model-picker-types";

function model(overrides: Partial<ModelListEntry> = {}): ModelListEntry {
  return {
    providerId: "antigravity",
    provider: AgentProvider.ANTIGRAVITY,
    providerName: "Antigravity",
    profileId: "profile-au",
    profileName: "antigravity work",
    badge: "AU",
    modelId: "gemini-4-neon",
    modelName: "Gemini 4 Neon",
    modelShortName: "4 Neon",
    description: "Fast multimodal model",
    efforts: [
      { id: "low", name: "Low", description: "" },
      { id: "high", name: "High", description: "" },
    ],
    defaultEffort: "high",
    ...overrides,
  };
}

describe("deriveShortBadge", () => {
  it("prefers the stored badge, normalizing to two uppercase alphanumerics", () => {
    expect(deriveShortBadge("au", "whatever")).toBe("AU");
    expect(deriveShortBadge(" a-u!xyz ", "whatever")).toBe("AU");
  });

  it("falls back to the profile name and returns undefined when nothing usable remains", () => {
    expect(deriveShortBadge("", "anthropic work")).toBe("AN");
    expect(deriveShortBadge("", "  ")).toBeUndefined();
  });
});

describe("shouldShowBadge", () => {
  it("shows configured badges and any provider with multiple profiles", () => {
    expect(shouldShowBadge("AU", 1)).toBe(true);
    expect(shouldShowBadge("", 2)).toBe(true);
    expect(shouldShowBadge("", 1)).toBe(false);
  });
});

describe("deriveModelShortName", () => {
  it("keeps provider short names and strips common vendor prefixes otherwise", () => {
    expect(deriveModelShortName("Gemini 4 Neon", "4 Neon")).toBe("4 Neon");
    expect(deriveModelShortName("Gemini 4 Neon", "")).toBe("4 Neon");
    expect(deriveModelShortName("Claude Opus 5.5", "")).toBe("Opus 5.5");
    expect(deriveModelShortName("Opus 5.5", "")).toBe("Opus 5.5");
  });
});

describe("filterModels", () => {
  it("matches across model name, description, account and provider", () => {
    const models = [
      model(),
      model({
        providerId: "codex",
        provider: AgentProvider.CODEX,
        providerName: "Codex",
        profileId: "profile-cx",
        profileName: "codex work",
        modelId: "gpt-5-codex",
        modelName: "GPT-5 Codex",
        description: "Long-running coding agent",
      }),
    ];

    expect(filterModels(models, "gpt")).toHaveLength(1);
    expect(filterModels(models, "coding agent")).toHaveLength(1);
    expect(filterModels(models, "codex work")).toHaveLength(1);
    expect(filterModels(models, "  NEON  ")).toHaveLength(1);
    expect(filterModels(models, "")).toHaveLength(2);
    expect(filterModels(models, "missing")).toHaveLength(0);
  });
});

describe("favorites", () => {
  const entry = model();

  it("toggles a favorite and captures the current effort", () => {
    const added = toggleFavorite([], entry, "low");
    expect(added).toHaveLength(1);
    expect(added[0]?.effort).toBe("low");
    expect(isFavorite(added, entry)).toBe(true);
    expect(favoriteKey(added[0]!)).toBe(favoriteKey(entry));

    const removed = toggleFavorite(added, entry, "low");
    expect(removed).toHaveLength(0);
  });

  it("falls back to the model default effort when the current effort is not supported", () => {
    const added = toggleFavorite([], entry, "ultra");
    expect(added[0]?.effort).toBe("high");
  });

  it("keys favorites by provider, profile and model but not effort", () => {
    const favorites: readonly FavoriteModel[] = [
      {
        providerId: "antigravity",
        provider: AgentProvider.ANTIGRAVITY,
        profileId: "profile-au",
        modelId: "gemini-4-neon",
        effort: "high",
        modelName: "Gemini 4 Neon",
        providerName: "Antigravity",
        profileName: "antigravity work",
        badge: "AU",
      },
    ];
    expect(isFavorite(favorites, entry)).toBe(true);
    expect(isFavorite(favorites, { ...entry, profileId: "other" })).toBe(false);
  });
});

describe("resolveModelEffort", () => {
  it("keeps a supported effort, otherwise uses the target model default", () => {
    const target = model();
    expect(resolveModelEffort(target, "low")).toBe("low");
    expect(resolveModelEffort(target, "ultra")).toBe("high");
    expect(resolveModelEffort(undefined, "high")).toBe("");
  });

  it("falls back to the first effort when the default is not advertised", () => {
    const target = model({ defaultEffort: "missing" });
    expect(resolveModelEffort(target, "ultra")).toBe("low");
  });
});

describe("findModel", () => {
  it("requires the exact provider/profile/model triple", () => {
    const models = [model()];
    expect(findModel(models, "antigravity", "profile-au", "gemini-4-neon")?.modelName).toBe(
      "Gemini 4 Neon",
    );
    expect(findModel(models, "antigravity", "other", "gemini-4-neon")).toBeUndefined();
  });
});

describe("compactModelName", () => {
  it("drops release noise and parenthetical qualifiers", () => {
    expect(compactModelName("DeepSeek V4.1 Flash Mixed")).toBe("DeepSeek V4.1 Flash");
    expect(compactModelName("Gemini 3 Pro (High)")).toBe("Gemini 3 Pro");
    expect(compactModelName("Opus 5.5 Preview Latest")).toBe("Opus 5.5");
  });

  it("keeps names that would otherwise become empty", () => {
    expect(compactModelName("Mixed")).toBe("Mixed");
    expect(compactModelName("gpt-5")).toBe("gpt-5");
  });
});
