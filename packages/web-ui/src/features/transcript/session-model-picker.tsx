// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Session } from "@soramux/proto-ts";
import Check from "~icons/lucide/check";
import ChevronDown from "~icons/lucide/chevron-down";
import { useState } from "react";
import { describeConnectError } from "../../api/errors";
import { useSetSessionModel } from "../../api/sessions";
import { AgentLogo } from "../../components/agent-logo";
import { cn } from "../../components/ui/cn";
import { Popover, PopoverContent, PopoverTrigger } from "../../components/ui/popover";
import { ToggleGroup, ToggleGroupItem } from "../../components/ui/toggle-group";
import { m } from "../../paraglide/messages.js";
import { describeSessionModel, parseSessionModelConfig } from "./session-model";

/**
 * Composer chip showing `agent · model · effort` for a running session. When
 * the agent supports live switching (ADR 0008), it opens a popover that calls
 * `SetSessionModel`; otherwise it is a read-only label.
 */
export function SessionModelPicker({
  session,
  providerName,
  disabled,
}: {
  readonly session: Session;
  readonly providerName: string;
  readonly disabled: boolean;
}) {
  const setModel = useSetSessionModel();
  const [open, setOpen] = useState(false);
  const config = parseSessionModelConfig(session.acpInitJson);
  const chip = describeSessionModel(session);

  const label = (
    <>
      <span className="flex size-5 shrink-0 items-center justify-center rounded-[5px] bg-primary text-[11px] font-semibold text-primary-foreground">
        <AgentLogo
          providerId={session.providerId}
          provider={session.provider}
          className="size-3.5"
        />
      </span>
      <span className="max-w-32 truncate">{chip.modelName ?? providerName}</span>
      {chip.effortName === undefined ? null : (
        <>
          <span className="text-muted-foreground/60">·</span>
          <span className="text-muted-foreground">{chip.effortName}</span>
        </>
      )}
    </>
  );

  if (!chip.switchable) {
    return (
      <span className="flex h-8 items-center gap-2 rounded-md px-1.5 text-[13px] text-foreground/85">
        {label}
      </span>
    );
  }

  const apply = (change: { modelId?: string; reasoningEffort?: string }) => {
    setModel.mutate({
      sessionId: session.sessionId,
      modelId: change.modelId ?? "",
      reasoningEffort: change.reasoningEffort ?? "",
    });
  };

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        disabled={disabled || setModel.isPending}
        aria-label={m.inspector_change_model_effort()}
        className="flex h-7 items-center gap-1.5 rounded-md px-1.5 text-xs text-foreground/85 transition-colors hover:bg-muted hover:text-foreground disabled:pointer-events-none disabled:opacity-60"
      >
        {label}
        <ChevronDown className="size-3.5 text-muted-foreground" aria-hidden="true" />
      </PopoverTrigger>
      <PopoverContent align="start" side="top" className="w-72 p-1.5">
        {(config.model?.choices.length ?? 0) > 0 ? (
          <div role="listbox" aria-label={m.transcript_mode()} className="flex flex-col gap-0.5">
            <div className="px-2 py-1.5 text-[11px] font-medium text-muted-foreground">
              {m.transcript_mode()}
            </div>
            {config.model?.choices.map((model) => {
              const selected = model.id === config.model?.currentValue;
              return (
                <button
                  key={model.id}
                  type="button"
                  role="option"
                  aria-selected={selected}
                  onClick={() => {
                    if (!selected) {
                      apply({ modelId: model.id });
                    }
                    setOpen(false);
                  }}
                  className={cn(
                    "flex items-center gap-2 rounded-md px-2 py-1.5 text-left hover:bg-muted",
                    selected && "bg-muted/70",
                  )}
                >
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className="text-[13px]">{model.name || model.id}</span>
                    {model.description.length > 0 ? (
                      <span className="truncate text-xs text-muted-foreground">
                        {model.description}
                      </span>
                    ) : null}
                  </span>
                  {selected ? <Check className="size-4" aria-hidden="true" /> : null}
                </button>
              );
            })}
          </div>
        ) : null}
        {(config.effort?.choices.length ?? 0) > 0 ? (
          <div className="mt-1 flex items-center gap-3 border-t border-border px-2 pt-2.5 pb-1">
            <span className="text-xs text-muted-foreground">{m.transcript_effort()}</span>
            <ToggleGroup
              type="single"
              aria-label={m.transcript_reasoning_effort()}
              value={config.effort?.currentValue ?? ""}
              onValueChange={(effort) => {
                if (effort.length > 0 && effort !== config.effort?.currentValue) {
                  apply({ reasoningEffort: effort });
                }
              }}
            >
              {config.effort?.choices.map((effort) => (
                <ToggleGroupItem key={effort.id} value={effort.id}>
                  {effort.name || effort.id}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
          </div>
        ) : null}
        {setModel.error ? (
          <p role="alert" className="px-2 pt-2 pb-1 text-xs text-destructive">
            {describeConnectError(setModel.error)}
          </p>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}
