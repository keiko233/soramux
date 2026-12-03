// SPDX-License-Identifier: AGPL-3.0-or-later

import type { FavoriteModel, ModelChoice, ModelListEntry } from "./model-picker-types";

const MODEL_NAME_PREFIXES = ["Gemini ", "Claude ", "GPT-", "OpenAI ", "Google "];

/**
 * Effective Icon Rail badge: an explicitly stored badge wins, otherwise the
 * first two ASCII alphanumerics of the profile name are uppercased.
 */
export function deriveShortBadge(storedBadge: string, profileName: string): string | undefined {
  const stored = Array.from(storedBadge)
    .filter((character) => /[A-Za-z0-9]/.test(character))
    .slice(0, 2)
    .join("")
    .toUpperCase();
  if (stored.length > 0) {
    return stored;
  }
  const derived = Array.from(profileName)
    .filter((character) => /[A-Za-z0-9]/.test(character))
    .slice(0, 2)
    .join("")
    .toUpperCase();
  return derived.length > 0 ? derived : undefined;
}

/** A badge only appears when the provider has multiple profiles or a badge is configured. */
export function shouldShowBadge(storedBadge: string, profileCount: number): boolean {
  return storedBadge.length > 0 || profileCount > 1;
}

/** Mirrors the daemon's display fallback when `ModelOption.short_name` is empty. */
export function deriveModelShortName(name: string, shortName: string): string {
  if (shortName.length > 0) {
    return shortName;
  }
  for (const prefix of MODEL_NAME_PREFIXES) {
    if (name.startsWith(prefix) && name.length > prefix.length) {
      return name.slice(prefix.length);
    }
  }
  return name;
}

const MODEL_NAME_NOISE = /\s+(?:mixed|preview|latest|experimental)$/i;

/**
 * Compact label for composer chips: drops parenthetical qualifiers and trailing
 * routing/release words so long catalog names fit next to the agent logo.
 */
export function compactModelName(name: string): string {
  let compact = name.replace(/\s*\([^)]*\)\s*$/, "").trim();
  let previous = "";
  while (previous !== compact) {
    previous = compact;
    compact = compact.replace(MODEL_NAME_NOISE, "").trim();
  }
  return compact.length > 0 ? compact : name;
}

function normalize(value: string): string {
  return value.trim().toLocaleLowerCase();
}

/**
 * Case-insensitive model search over name, id, description, account and
 * provider names. Empty queries match everything.
 */
export function filterModels(
  models: readonly ModelListEntry[],
  query: string,
): readonly ModelListEntry[] {
  const needle = normalize(query);
  if (needle.length === 0) {
    return models;
  }
  return models.filter((model) =>
    [model.modelName, model.modelId, model.description, model.profileName, model.providerName]
      .join("\n")
      .toLocaleLowerCase()
      .includes(needle),
  );
}

export function favoriteKey(
  choice: Pick<ModelChoice, "providerId" | "profileId" | "modelId">,
): string {
  return [choice.providerId, choice.profileId, choice.modelId].join("\u0000");
}

export function isFavorite(
  favorites: readonly FavoriteModel[],
  choice: Pick<ModelChoice, "providerId" | "profileId" | "modelId">,
): boolean {
  const key = favoriteKey(choice);
  return favorites.some((favorite) => favoriteKey(favorite) === key);
}

/**
 * Toggles a model's favorite entry. Adding a favorite records the currently
 * selected effort when it is valid for that model; removing clears it.
 */
export function toggleFavorite(
  favorites: readonly FavoriteModel[],
  model: ModelListEntry,
  effort: string,
): readonly FavoriteModel[] {
  const key = favoriteKey(model);
  const existing = favorites.some((favorite) => favoriteKey(favorite) === key);
  if (existing) {
    return favorites.filter((favorite) => favoriteKey(favorite) !== key);
  }
  const chosenEffort = model.efforts.some((option) => option.id === effort)
    ? effort
    : model.efforts.some((option) => option.id === model.defaultEffort)
      ? model.defaultEffort
      : (model.efforts[0]?.id ?? "");
  return [
    ...favorites,
    {
      providerId: model.providerId,
      profileId: model.profileId,
      modelId: model.modelId,
      effort: chosenEffort,
      modelName: model.modelName,
      providerName: model.providerName,
      profileName: model.profileName,
      badge: model.badge,
      provider: model.provider,
    },
  ];
}

/**
 * Picks the effort after a model change: keep the current effort when the
 * target model supports it, otherwise use the target's default effort (falling
 * back to its first advertised effort).
 */
export function resolveModelEffort(
  model: ModelListEntry | undefined,
  currentEffort: string,
): string {
  if (model === undefined) {
    return "";
  }
  if (model.efforts.some((effort) => effort.id === currentEffort)) {
    return currentEffort;
  }
  if (model.efforts.some((effort) => effort.id === model.defaultEffort)) {
    return model.defaultEffort;
  }
  return model.efforts[0]?.id ?? "";
}

export function findModel(
  models: readonly ModelListEntry[],
  providerId: string,
  profileId: string,
  modelId: string,
): ModelListEntry | undefined {
  return models.find(
    (model) =>
      model.providerId === providerId && model.profileId === profileId && model.modelId === modelId,
  );
}
