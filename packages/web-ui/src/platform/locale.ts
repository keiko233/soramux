// SPDX-License-Identifier: AGPL-3.0-or-later

import { useSyncExternalStore } from "react";
import { m } from "../paraglide/messages.js";
import {
  baseLocale,
  getLocale,
  isLocale,
  locales,
  localStorageKey,
  setLocale,
  type Locale,
} from "../paraglide/runtime.js";
import { getWindowBus } from "./window-bus";

export type AppLocale = Locale;

export const SUPPORTED_LOCALES: readonly AppLocale[] = locales;
export const LOCALE_STORAGE_KEY = localStorageKey;

const listeners = new Set<() => void>();
let currentLocaleSnapshot: AppLocale = getLocale();

function notifyLocaleListeners(): void {
  for (const listener of listeners) {
    listener();
  }
}

export function syncDocumentLocale(locale: AppLocale = getActiveLocale()): void {
  if (typeof globalThis.document !== "undefined") {
    globalThis.document.documentElement.lang = locale;
    globalThis.document.title = m.app_title();
  }
}

export function getActiveLocale(): AppLocale {
  currentLocaleSnapshot = getLocale();
  return currentLocaleSnapshot;
}

export function applyLocaleLocally(nextLocale: string): boolean {
  if (!isLocale(nextLocale)) {
    return false;
  }
  const previous = currentLocaleSnapshot;
  currentLocaleSnapshot = nextLocale;
  setLocale(nextLocale, { reload: false });
  syncDocumentLocale(nextLocale);
  if (previous !== nextLocale) {
    notifyLocaleListeners();
    return true;
  }
  return false;
}

export function switchLocaleAcrossWindows(nextLocale: AppLocale): boolean {
  const previous = currentLocaleSnapshot;
  currentLocaleSnapshot = nextLocale;
  setLocale(nextLocale, { reload: false });
  syncDocumentLocale(nextLocale);
  if (previous !== nextLocale) {
    notifyLocaleListeners();
    const bus = getWindowBus();
    bus.publish({
      type: "locale:changed",
      locale: nextLocale,
      sourceId: bus.sourceId,
    });
    return true;
  }
  return false;
}

export function isSupportedLocale(value: string): value is AppLocale {
  return isLocale(value);
}

function subscribeLocale(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function useLocale(): AppLocale {
  return useSyncExternalStore(subscribeLocale, getActiveLocale, () => baseLocale);
}
