// SPDX-License-Identifier: AGPL-3.0-or-later

import { RuntimeMode } from "@soramux/proto-ts";
import Check from "~icons/solar/check-linear";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import { cn } from "../../components/ui/cn";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "../../components/ui/dropdown-menu";
import { m } from "../../paraglide/messages.js";
import {
  RUNTIME_MODE_OPTIONS,
  effectiveRuntimeMode,
  runtimeModeHelp,
  runtimeModeLabel,
} from "./runtime-mode";

/** Bottom-right permission-policy selector shared by Home and running sessions. */
export function RuntimeModeSelect({
  value,
  onChange,
  disabled = false,
  pending = false,
}: {
  readonly value: RuntimeMode;
  readonly onChange: (mode: RuntimeMode) => void;
  readonly disabled?: boolean;
  readonly pending?: boolean;
}) {
  const effective = effectiveRuntimeMode(value);
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          disabled={disabled || pending}
          aria-label={m.runtime_mode_aria()}
          title={runtimeModeHelp(effective)}
          className="inline-flex h-6 items-center gap-1 bg-s2 px-2 text-xs font-medium text-tx2 transition-colors hover:bg-s3 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:pointer-events-none disabled:opacity-50"
        >
          <span className="max-w-36 truncate">{runtimeModeLabel(effective)}</span>
          <ChevronDown className="size-3 shrink-0 text-tx3" aria-hidden="true" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" side="top" className="w-64 p-1">
        {RUNTIME_MODE_OPTIONS.map((option) => {
          const selected = option.value === effective;
          return (
            <DropdownMenuItem
              key={option.value}
              onSelect={() => {
                if (!selected) {
                  onChange(option.value);
                }
              }}
              className="items-start gap-2 py-1.5"
            >
              <Check
                className={cn("mt-0.5 size-3.5 shrink-0", selected ? "opacity-100" : "opacity-0")}
                aria-hidden="true"
              />
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="text-[13px] text-foreground">{option.label()}</span>
                <span className="text-[11px] leading-4 text-tx3">
                  {runtimeModeHelp(option.value)}
                </span>
              </span>
            </DropdownMenuItem>
          );
        })}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
