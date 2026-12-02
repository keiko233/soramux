// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useLayoutEffect, useRef, useState, type RefObject } from "react";

const BOTTOM_THRESHOLD_PX = 48;

export function isNearBottom(
  element: Pick<HTMLElement, "scrollHeight" | "scrollTop" | "clientHeight">,
): boolean {
  return element.scrollHeight - element.scrollTop - element.clientHeight <= BOTTOM_THRESHOLD_PX;
}

export function useScrollFollow(): {
  readonly ref: RefObject<HTMLDivElement | null>;
  readonly pinned: boolean;
  readonly jumpToLatest: () => void;
  readonly onScroll: () => void;
} {
  const ref = useRef<HTMLDivElement>(null);
  const [pinned, setPinned] = useState(true);

  const jumpToLatest = useCallback(() => {
    const element = ref.current;
    if (element !== null) {
      element.scrollTop = element.scrollHeight;
      setPinned(true);
    }
  }, []);

  const onScroll = useCallback(() => {
    const element = ref.current;
    if (element !== null) {
      setPinned(isNearBottom(element));
    }
  }, []);

  useLayoutEffect(() => {
    if (pinned) {
      const element = ref.current;
      if (element !== null) {
        element.scrollTop = element.scrollHeight;
      }
    }
  });

  return { ref, pinned, jumpToLatest, onScroll };
}
