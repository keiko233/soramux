// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect } from "react";

/** Registers `Cmd/Ctrl+Shift+M` to open the composer's model picker. */
export function usePickerShortcut(onOpen: () => void): void {
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        (event.metaKey || event.ctrlKey) &&
        event.shiftKey &&
        event.key.toLowerCase() === "m" &&
        !event.defaultPrevented
      ) {
        event.preventDefault();
        onOpen();
      }
    };
    globalThis.window?.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.window?.removeEventListener("keydown", onKeyDown);
    };
  }, [onOpen]);
}
