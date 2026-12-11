// SPDX-License-Identifier: AGPL-3.0-or-later

import type { RefObject } from "react";
import { Button } from "../../components/ui/button";
import { m } from "../../paraglide/messages.js";

interface VirtualTerminalKey {
  readonly id: string;
  readonly label: string;
  readonly key: string;
  readonly code: string;
  readonly ctrlKey?: boolean;
}

const VIRTUAL_KEYS: readonly VirtualTerminalKey[] = [
  { id: "esc", label: "Esc", key: "Escape", code: "Escape" },
  { id: "tab", label: "Tab", key: "Tab", code: "Tab" },
  { id: "ctrl-c", label: "Ctrl+C", key: "c", code: "KeyC", ctrlKey: true },
  { id: "ctrl-d", label: "Ctrl+D", key: "d", code: "KeyD", ctrlKey: true },
  { id: "up", label: "↑", key: "ArrowUp", code: "ArrowUp" },
  { id: "down", label: "↓", key: "ArrowDown", code: "ArrowDown" },
  { id: "left", label: "←", key: "ArrowLeft", code: "ArrowLeft" },
  { id: "right", label: "→", key: "ArrowRight", code: "ArrowRight" },
  { id: "slash", label: "/", key: "/", code: "Slash" },
];

export function MobileTerminalKeybar({
  containerRef,
}: {
  readonly containerRef: RefObject<HTMLDivElement | null>;
}) {
  const sendVirtualKey = (spec: VirtualTerminalKey) => {
    const helper = containerRef.current?.querySelector<HTMLTextAreaElement>(
      "textarea.xterm-helper-textarea",
    );
    if (!helper) {
      return;
    }
    helper.focus();
    helper.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: spec.key,
        code: spec.code,
        ctrlKey: spec.ctrlKey ?? false,
        bubbles: true,
        cancelable: true,
      }),
    );
  };

  return (
    <div
      role="toolbar"
      aria-label={m.spec06_pad_5()}
      className="flex shrink-0 items-center gap-1 overflow-x-auto border-t border-b1 bg-s1 px-2 py-1.5 md:hidden"
    >
      {VIRTUAL_KEYS.map((spec) => (
        <Button
          key={spec.id}
          type="button"
          size="sm"
          variant="secondary"
          className="h-7 shrink-0 px-2 font-mono text-[11px]"
          onClick={() => sendVirtualKey(spec)}
        >
          {spec.label}
        </Button>
      ))}
    </div>
  );
}
