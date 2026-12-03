// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect } from "react";
import type { InteractionMode } from "./composer-controls";

/** Toggles Default / Plan with `Shift+Tab` while the composer owns focus. */
export function useInteractionModeShortcut(
  current: InteractionMode,
  onChange: (mode: InteractionMode) => void,
  enabled = true,
): void {
  useEffect(() => {
    if (!enabled || !globalThis.window?.addEventListener) {
      return undefined;
    }
    const target = globalThis.window;
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.key === "Tab" &&
        event.shiftKey &&
        !event.metaKey &&
        !event.ctrlKey &&
        !event.altKey &&
        !event.defaultPrevented
      ) {
        event.preventDefault();
        onChange(current === "plan" ? "default" : "plan");
      }
    };
    target.addEventListener("keydown", onKeyDown);
    return () => {
      target.removeEventListener("keydown", onKeyDown);
    };
  }, [current, enabled, onChange]);
}
