// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useState } from "react";

const STORAGE_KEY = "soramux:sidebar-project-filter";

/** Project id used for sessions that belong to no registered project. */
export const NO_PROJECT_KEY = "";

function read(): ReadonlySet<string> | null {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (raw === null || raw === undefined) {
      return null;
    }
    const parsed: unknown = JSON.parse(raw);
    if (Array.isArray(parsed) && parsed.every((item) => typeof item === "string")) {
      return new Set(parsed as string[]);
    }
  } catch {
    // Fall through to "all projects" when storage is unavailable or corrupt.
  }
  return null;
}

function write(selection: ReadonlySet<string> | null): void {
  try {
    if (selection === null) {
      globalThis.localStorage?.removeItem(STORAGE_KEY);
    } else {
      globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify([...selection]));
    }
  } catch {
    // Storage can be unavailable in private browsing or non-browser hosts.
  }
}

export interface ProjectFilter {
  /** `null` means every project is shown. */
  readonly selection: ReadonlySet<string> | null;
  readonly showAll: () => void;
  readonly toggle: (projectId: string, allProjectIds: readonly string[]) => void;
}

export function useProjectFilter(): ProjectFilter {
  const [selection, setSelection] = useState<ReadonlySet<string> | null>(read);

  const update = useCallback((next: ReadonlySet<string> | null) => {
    setSelection(next);
    write(next);
  }, []);

  const showAll = useCallback(() => update(null), [update]);

  const toggle = useCallback(
    (projectId: string, allProjectIds: readonly string[]) => {
      const next = new Set(selection ?? allProjectIds);
      if (next.has(projectId)) {
        next.delete(projectId);
      } else {
        next.add(projectId);
      }
      update(allProjectIds.every((id) => next.has(id)) ? null : next);
    },
    [selection, update],
  );

  return { selection, showAll, toggle };
}
