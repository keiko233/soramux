// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useMemo, useSyncExternalStore } from "react";
import {
  HIDDEN_MODELS_STORAGE_KEY,
  loadHiddenModels,
  parseHiddenModels,
  saveHiddenModels,
  setModelsHidden,
} from "./model-visibility";

const listeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  const onStorage = (event: StorageEvent) => {
    if (event.key === HIDDEN_MODELS_STORAGE_KEY || event.key === null) {
      listener();
    }
  };
  window.addEventListener("storage", onStorage);
  return () => {
    listeners.delete(listener);
    window.removeEventListener("storage", onStorage);
  };
}

function snapshot(): string {
  try {
    return globalThis.localStorage.getItem(HIDDEN_MODELS_STORAGE_KEY) ?? "";
  } catch {
    return "";
  }
}

export interface HiddenModelsController {
  readonly hidden: ReadonlySet<string>;
  readonly setHidden: (keys: readonly string[], hidden: boolean) => void;
}

/** Browser-local model visibility, shared across windows via the `storage` event. */
export function useHiddenModels(): HiddenModelsController {
  const raw = useSyncExternalStore(subscribe, snapshot, () => "");
  const hidden = useMemo(() => parseHiddenModels(raw), [raw]);
  const setHidden = useCallback((keys: readonly string[], isHidden: boolean) => {
    saveHiddenModels(setModelsHidden(loadHiddenModels(), keys, isHidden));
    for (const listener of listeners) {
      listener();
    }
  }, []);
  return { hidden, setHidden };
}
