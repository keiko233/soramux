// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useState } from "react";
import { loadModelFavorites, saveModelFavorites, type StorageLike } from "./model-favorites";
import type { FavoriteModel, ModelListEntry } from "./model-picker-types";
import { toggleFavorite } from "./model-picker-logic";

export interface ModelFavoritesController {
  readonly favorites: readonly FavoriteModel[];
  readonly toggle: (model: ModelListEntry, effort: string) => void;
  readonly isSaved: (choice: {
    readonly providerId: string;
    readonly profileId: string;
    readonly modelId: string;
  }) => boolean;
}

/** Browser-local favorite models; storage failures degrade to an empty list. */
export function useModelFavorites(storage?: StorageLike): ModelFavoritesController {
  const [favorites, setFavorites] = useState<readonly FavoriteModel[]>(() =>
    loadModelFavorites(storage),
  );

  const toggle = useCallback(
    (model: ModelListEntry, effort: string) => {
      setFavorites((current) => {
        const next = toggleFavorite(current, model, effort);
        saveModelFavorites(next, storage);
        return next;
      });
    },
    [storage],
  );

  const isSaved = useCallback(
    (choice: {
      readonly providerId: string;
      readonly profileId: string;
      readonly modelId: string;
    }) =>
      favorites.some(
        (favorite) =>
          favorite.providerId === choice.providerId &&
          favorite.profileId === choice.profileId &&
          favorite.modelId === choice.modelId,
      ),
    [favorites],
  );

  return { favorites, toggle, isSaved };
}
