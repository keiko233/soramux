// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useEffect, useState } from "react";

const STORAGE_KEY = "soramux:session-inspector-open";

function readInspectorOpen(): boolean {
  try {
    return globalThis.localStorage?.getItem(STORAGE_KEY) !== "false";
  } catch {
    return true;
  }
}

function writeInspectorOpen(open: boolean): void {
  try {
    globalThis.localStorage?.setItem(STORAGE_KEY, open ? "true" : "false");
  } catch {
    // Storage is unavailable in private browsing or non-browser hosts.
  }
}

export function useSessionInspector(): {
  readonly inspectorOpen: boolean;
  readonly toggleInspector: () => void;
} {
  const [inspectorOpen, setInspectorOpen] = useState(readInspectorOpen);

  useEffect(() => {
    writeInspectorOpen(inspectorOpen);
  }, [inspectorOpen]);

  const toggleInspector = useCallback(() => {
    setInspectorOpen((current) => !current);
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "i") {
        event.preventDefault();
        setInspectorOpen((current) => !current);
      }
    };
    globalThis.window?.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.window?.removeEventListener("keydown", onKeyDown);
    };
  }, []);

  return { inspectorOpen, toggleInspector };
}
