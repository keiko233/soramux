// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import { deriveShortBadge } from "./model-picker-logic";
import type { FavoriteModel } from "./model-picker-types";

export const MODEL_FAVORITES_STORAGE_KEY = "soramux:model-picker-favorites";

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

interface StoredFavorite {
  readonly providerId: string;
  readonly profileId: string;
  readonly modelId: string;
  readonly effort: string;
  readonly modelName?: string;
  readonly providerName?: string;
  readonly profileName?: string;
  readonly badge?: string;
  readonly provider?: number;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function stringField(value: unknown): string {
  return typeof value === "string" ? value : "";
}

function providerOf(value: unknown): AgentProvider {
  return typeof value === "number" && value in AgentProvider
    ? (value as AgentProvider)
    : AgentProvider.UNSPECIFIED;
}

function defaultStorage(): StorageLike | undefined {
  try {
    return globalThis.localStorage;
  } catch {
    return undefined;
  }
}

function toFavorite(entry: StoredFavorite): FavoriteModel {
  const profileName = entry.profileName ?? "";
  return {
    providerId: entry.providerId,
    profileId: entry.profileId,
    modelId: entry.modelId,
    effort: entry.effort,
    modelName: entry.modelName ?? "",
    providerName: entry.providerName ?? "",
    profileName,
    badge: entry.badge ?? deriveShortBadge("", profileName),
    provider: providerOf(entry.provider),
  };
}

export function loadModelFavorites(
  storage: StorageLike | undefined = defaultStorage(),
): readonly FavoriteModel[] {
  if (storage === undefined) {
    return [];
  }
  try {
    const raw = storage.getItem(MODEL_FAVORITES_STORAGE_KEY);
    if (raw === null || raw.length === 0) {
      return [];
    }
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) {
      return [];
    }
    const favorites: FavoriteModel[] = [];
    for (const item of parsed) {
      if (!isRecord(item)) {
        continue;
      }
      const providerId = stringField(item.providerId);
      const profileId = stringField(item.profileId);
      const modelId = stringField(item.modelId);
      if (providerId.length === 0 || modelId.length === 0) {
        continue;
      }
      favorites.push(
        toFavorite({
          providerId,
          profileId,
          modelId,
          effort: stringField(item.effort),
          ...(typeof item.modelName === "string" ? { modelName: item.modelName } : {}),
          ...(typeof item.providerName === "string" ? { providerName: item.providerName } : {}),
          ...(typeof item.profileName === "string" ? { profileName: item.profileName } : {}),
          ...(typeof item.badge === "string" ? { badge: item.badge } : {}),
          ...(typeof item.provider === "number" ? { provider: item.provider } : {}),
        }),
      );
    }
    return favorites;
  } catch {
    return [];
  }
}

export function saveModelFavorites(
  favorites: readonly FavoriteModel[],
  storage: StorageLike | undefined = defaultStorage(),
): void {
  if (storage === undefined) {
    return;
  }
  try {
    storage.setItem(MODEL_FAVORITES_STORAGE_KEY, JSON.stringify(favorites));
  } catch {
    // Storage may be unavailable or full in private browsing / non-browser hosts.
  }
}
