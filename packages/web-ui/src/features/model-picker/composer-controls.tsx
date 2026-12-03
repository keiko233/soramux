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
import { ToggleGroup, ToggleGroupItem } from "../../components/ui/toggle-group";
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

export type InteractionMode = "default" | "plan";

/**
 * Interaction-mode pill (`Default` / `Plan`) mapped onto ACP `mode_id`. Plan is
 * only offered when the session advertises that mode id.
 */
export function InteractionModePill({
  value,
  onChange,
  defaultAvailable,
  planAvailable,
  disabled = false,
}: {
  readonly value: InteractionMode;
  readonly onChange: (mode: InteractionMode) => void;
  readonly defaultAvailable: boolean;
  readonly planAvailable: boolean;
  readonly disabled?: boolean;
}) {
  const available = defaultAvailable || planAvailable;
  const both = defaultAvailable && planAvailable;
  if (both) {
    return (
      <ToggleGroup
        type="single"
        value={value}
        aria-label={m.interaction_mode_aria()}
        disabled={disabled}
        onValueChange={(next) => {
          if (next === "default" || next === "plan") {
            onChange(next);
          }
        }}
        className="h-7"
      >
        <ToggleGroupItem
          value="default"
          size="sm"
          aria-label={m.interaction_mode_default()}
          title={m.interaction_mode_toggle_hint()}
          className="h-6 bg-s2 px-2 text-tx2 data-[state=on]:bg-s3 data-[state=on]:text-foreground"
        >
          <span className="size-1.5 rounded-full bg-status-idle" aria-hidden="true" />
          {m.interaction_mode_default()}
        </ToggleGroupItem>
        <ToggleGroupItem
          value="plan"
          size="sm"
          aria-label={m.interaction_mode_plan()}
          title={m.interaction_mode_toggle_hint()}
          className="h-6 bg-s2 px-2 text-tx2 data-[state=on]:bg-s3 data-[state=on]:text-warn"
        >
          <span className="size-1.5 rounded-full bg-warn" aria-hidden="true" />
          {m.interaction_mode_plan()}
        </ToggleGroupItem>
      </ToggleGroup>
    );
  }
  const toggle = () => {
    if (disabled) {
      return;
    }
    onChange(value === "plan" ? "default" : "plan");
  };
  return (
    <button
      type="button"
      disabled={disabled}
      aria-label={m.interaction_mode_aria()}
      aria-pressed={value === "plan"}
      title={available ? m.interaction_mode_toggle_hint() : m.interaction_mode_unavailable()}
      onClick={toggle}
      className={cn(
        "inline-flex h-6 items-center gap-1.5 px-2 text-xs font-medium transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:pointer-events-none",
        value === "plan" ? "bg-s3 text-warn" : "bg-s2 text-tx2 hover:bg-s3 hover:text-foreground",
        disabled && "opacity-50",
      )}
    >
      <span
        className={cn("size-1.5 rounded-full", value === "plan" ? "bg-warn" : "bg-status-idle")}
        aria-hidden="true"
      />
      {value === "plan" ? m.interaction_mode_plan() : m.interaction_mode_default()}
    </button>
  );
}
