// SPDX-License-Identifier: AGPL-3.0-or-later

import type { StorageLike } from "./model-favorites";

export const HIDDEN_MODELS_STORAGE_KEY = "soramux:hidden-models";

/** Stable key for one model of one provider account. */
export function hiddenModelKey(providerId: string, profileId: string, modelId: string): string {
  return `${providerId}\u0000${profileId}\u0000${modelId}`;
}

function defaultStorage(): StorageLike | undefined {
  try {
    return globalThis.localStorage;
  } catch {
    return undefined;
  }
}

/** Parses the stored JSON; anything malformed yields an empty set. */
export function parseHiddenModels(raw: string | null): ReadonlySet<string> {
  try {
    const parsed: unknown = raw === null || raw.length === 0 ? [] : JSON.parse(raw);
    return new Set(
      Array.isArray(parsed)
        ? parsed.filter((item): item is string => typeof item === "string")
        : [],
    );
  } catch {
    return new Set();
  }
}

export function loadHiddenModels(
  storage: StorageLike | undefined = defaultStorage(),
): ReadonlySet<string> {
  if (storage === undefined) {
    return new Set();
  }
  try {
    return parseHiddenModels(storage.getItem(HIDDEN_MODELS_STORAGE_KEY));
  } catch {
    return new Set();
  }
}

export function saveHiddenModels(
  hidden: ReadonlySet<string>,
  storage: StorageLike | undefined = defaultStorage(),
): void {
  if (storage === undefined) {
    return;
  }
  try {
    storage.setItem(HIDDEN_MODELS_STORAGE_KEY, JSON.stringify([...hidden]));
  } catch {
    // Storage may be unavailable or full; visibility then resets on reload.
  }
}

/** Returns a new set with `keys` hidden or shown. */
export function setModelsHidden(
  hidden: ReadonlySet<string>,
  keys: readonly string[],
  isHidden: boolean,
): ReadonlySet<string> {
  const next = new Set(hidden);
  for (const key of keys) {
    if (isHidden) {
      next.add(key);
    } else {
      next.delete(key);
    }
  }
  return next;
}
