// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect, useState } from "react";

const STORAGE_KEY = "soramux:sidebar-collapsed";

function readSidebarCollapsed(): boolean {
  try {
    return globalThis.localStorage?.getItem(STORAGE_KEY) === "true";
  } catch {
    return false;
  }
}

function writeSidebarCollapsed(collapsed: boolean): void {
  try {
    globalThis.localStorage?.setItem(STORAGE_KEY, collapsed ? "true" : "false");
  } catch {
    // Storage can be unavailable in private browsing or non-browser hosts.
  }
}

export function useSidebarCollapsed(): {
  readonly collapsed: boolean;
  readonly setCollapsed: (collapsed: boolean) => void;
  readonly toggle: () => void;
} {
  const [collapsed, setCollapsedState] = useState(readSidebarCollapsed);

  useEffect(() => {
    writeSidebarCollapsed(collapsed);
  }, [collapsed]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "b") {
        event.preventDefault();
        setCollapsedState((current) => !current);
      }
    };
    globalThis.window?.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.window?.removeEventListener("keydown", onKeyDown);
    };
  }, []);

  return {
    collapsed,
    setCollapsed: setCollapsedState,
    toggle: () => setCollapsedState((current) => !current),
  };
}
