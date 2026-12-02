// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider, type AgentCapability } from "@soramux/proto-ts";
import { Check, ChevronDown } from "lucide-react";
import { useMemo, useState } from "react";
import { useAccounts, useQuotaSnapshots } from "../../../../api/accounts";
import { cn } from "../../../../components/ui/cn";
import { Input } from "../../../../components/ui/input";
import { Popover, PopoverContent, PopoverTrigger } from "../../../../components/ui/popover";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../../../components/ui/select";
import { ToggleGroup, ToggleGroupItem } from "../../../../components/ui/toggle-group";
import { isAgentAvailable, providerMonogram } from "./composer-state";

const DEFAULT_ACCOUNT_SENTINEL = "__default__";

function findFiveHourQuota(
  windows: readonly { readonly windowName: string; readonly usedPercent: number }[],
): number | undefined {
  const fiveHour = windows.find(
    (window) =>
      window.windowName.toLowerCase().includes("5h") ||
      window.windowName.toLowerCase().includes("5-hour"),
  );
  const chosen = fiveHour ?? windows[0];
  return chosen === undefined ? undefined : Math.min(100, Math.max(0, chosen.usedPercent));
}

export interface AgentModelPickerProps {
  readonly agents: readonly AgentCapability[];
  readonly loading: boolean;
  readonly selectedProvider: AgentProvider;
  readonly selectedModelId: string;
  readonly selectedEffort: string;
  readonly selectedProfileId: string;
  readonly customCommand: string;
  readonly onSelectProvider: (provider: AgentProvider) => void;
  readonly onSelectModel: (modelId: string) => void;
  readonly onSelectEffort: (effort: string) => void;
  readonly onSelectProfile: (profileId: string) => void;
  readonly onCustomCommandChange: (command: string) => void;
}

export function AgentModelPicker({
  agents,
  loading,
  selectedProvider,
  selectedModelId,
  selectedEffort,
  selectedProfileId,
  customCommand,
  onSelectProvider,
  onSelectModel,
  onSelectEffort,
  onSelectProfile,
  onCustomCommandChange,
}: AgentModelPickerProps) {
  const [open, setOpen] = useState(false);
  const accountsQuery = useAccounts(selectedProvider);
  const snapshotsQuery = useQuotaSnapshots([]);

  const activeAgent = useMemo(
    () => agents.find((agent) => agent.provider === selectedProvider),
    [agents, selectedProvider],
  );

  const providerAccounts = useMemo(
    () =>
      (accountsQuery.data?.accounts ?? []).filter(
        (account) => account.provider === selectedProvider,
      ),
    [accountsQuery.data?.accounts, selectedProvider],
  );

  const effectiveProfileId = providerAccounts.some(
    (account) => account.profileId === selectedProfileId,
  )
    ? selectedProfileId
    : "";

  const quotaPercent = useMemo(() => {
    const targetAccountId =
      effectiveProfileId.length > 0
        ? effectiveProfileId
        : (providerAccounts.find((account) => account.authReady) ?? providerAccounts[0])?.profileId;
    if (targetAccountId === undefined) {
      return undefined;
    }
    const snapshot = snapshotsQuery.data?.snapshots.find(
      (entry) => entry.profileId === targetAccountId,
    );
    return snapshot === undefined ? undefined : findFiveHourQuota(snapshot.windows);
  }, [effectiveProfileId, providerAccounts, snapshotsQuery.data?.snapshots]);

  const activeModelName = useMemo(() => {
    if (selectedProvider === AgentProvider.CUSTOM) {
      return customCommand.trim() || "Custom command";
    }
    if (selectedModelId.length === 0) {
      return "Agent default";
    }
    return (
      activeAgent?.models.find((model) => model.id === selectedModelId)?.name ?? selectedModelId
    );
  }, [activeAgent, customCommand, selectedModelId, selectedProvider]);

  const activeEffortName = useMemo(() => {
    if (selectedProvider === AgentProvider.CUSTOM || selectedEffort.length === 0) {
      return undefined;
    }
    return (
      activeAgent?.efforts.find((effort) => effort.id === selectedEffort)?.name ?? selectedEffort
    );
  }, [activeAgent, selectedEffort, selectedProvider]);

  const providerDisplayName =
    activeAgent?.displayName || (loading ? "Loading agents…" : "Select agent");

  const showDefaultModelRow =
    selectedProvider !== AgentProvider.CUSTOM &&
    (activeAgent === undefined ||
      activeAgent.models.length === 0 ||
      activeAgent.defaultModelId.length === 0 ||
      selectedModelId.length === 0);

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-haspopup="dialog"
          aria-expanded={open}
          className="inline-flex h-8 max-w-full items-center gap-2 rounded-lg px-2 pl-1.5 text-[13px] text-foreground/90 transition-colors hover:bg-accent hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
        >
          <span className="flex size-5 shrink-0 items-center justify-center rounded-[5px] bg-primary text-[11px] font-semibold text-primary-foreground">
            {providerMonogram(selectedProvider)}
          </span>
          <span className="truncate">{providerDisplayName}</span>
          <span className="text-muted-foreground/50">·</span>
          <span className="max-w-36 truncate">{activeModelName}</span>
          {activeEffortName !== undefined ? (
            <>
              <span className="text-muted-foreground/50">·</span>
              <span className="text-muted-foreground">{activeEffortName}</span>
            </>
          ) : null}
          <ChevronDown className="size-3.5 shrink-0 text-muted-foreground" />
        </button>
      </PopoverTrigger>

      <PopoverContent
        align="start"
        sideOffset={8}
        aria-label="Choose agent, model and effort"
        className="w-[min(92vw,540px)] overflow-hidden p-0"
      >
        <div className="grid sm:grid-cols-[200px_minmax(0,1fr)]">
          <div className="border-b border-border p-1.5 sm:border-r sm:border-b-0">
            <div className="px-2 py-1.5 text-[11px] font-medium text-muted-foreground">Agent</div>
            <div className="flex flex-col gap-0.5">
              {agents.map((agent) => {
                const available = isAgentAvailable(agent);
                const selected = agent.provider === selectedProvider;
                const transportLabel = agent.acpAvailable
                  ? "ACP"
                  : agent.ptyAvailable
                    ? "PTY"
                    : "not installed";
                return (
                  <button
                    key={agent.provider}
                    type="button"
                    disabled={!available}
                    title={
                      available
                        ? `${agent.displayName}${agent.version ? ` (${agent.version})` : ""}`
                        : `${agent.displayName} is not installed on this machine`
                    }
                    onClick={() => onSelectProvider(agent.provider)}
                    className={cn(
                      "flex h-8.5 w-full items-center gap-2 rounded-[7px] px-2 text-left text-[13px] transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                      selected
                        ? "bg-secondary text-foreground"
                        : "text-foreground/90 hover:bg-accent",
                      !available && "cursor-not-allowed opacity-45 hover:bg-transparent",
                    )}
                  >
                    <span className="flex size-5 shrink-0 items-center justify-center rounded-[5px] bg-accent text-[11px] font-semibold text-foreground/90">
                      {providerMonogram(agent.provider)}
                    </span>
                    <span className="min-w-0 flex-1 truncate">{agent.displayName}</span>
                    <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
                      {transportLabel}
                    </span>
                  </button>
                );
              })}
              {!loading && agents.length === 0 ? (
                <p className="px-2 py-3 text-xs text-muted-foreground">No agents reported.</p>
              ) : null}
            </div>
          </div>

          <div className="p-1.5">
            <div className="px-2 py-1.5 text-[11px] font-medium text-muted-foreground">
              {selectedProvider === AgentProvider.CUSTOM ? "Command" : "Model"}
            </div>
            {selectedProvider === AgentProvider.CUSTOM ? (
              <div className="flex flex-col gap-2 p-2">
                <label htmlFor="composer-custom-command" className="sr-only">
                  Custom command
                </label>
                <Input
                  id="composer-custom-command"
                  value={customCommand}
                  onChange={(event) => onCustomCommandChange(event.target.value)}
                  placeholder="e.g. aider, claude, bash"
                  className="h-8.5 font-mono text-xs"
                />
                <p className="text-xs leading-relaxed text-muted-foreground">
                  Runs the custom command interactively in a PTY inside the session directory.
                </p>
              </div>
            ) : (
              <div className="flex max-h-60 flex-col gap-0.5 overflow-y-auto">
                {showDefaultModelRow ? (
                  <button
                    type="button"
                    onClick={() => onSelectModel("")}
                    className={cn(
                      "flex w-full items-center gap-2.5 rounded-[7px] px-2 py-2 text-left transition-colors hover:bg-accent focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                      selectedModelId === "" && "bg-card",
                    )}
                  >
                    <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span className="text-[13px] text-foreground">Agent default</span>
                      <span className="text-xs text-muted-foreground">
                        {activeAgent && activeAgent.models.length > 0
                          ? "Let the agent choose its configured default model"
                          : "Model list is reported by the agent over ACP"}
                      </span>
                    </span>
                    {selectedModelId === "" ? (
                      <Check className="size-4 shrink-0 text-foreground" />
                    ) : null}
                  </button>
                ) : null}
                {(activeAgent?.models ?? []).map((model) => {
                  const selected = model.id === selectedModelId;
                  return (
                    <button
                      key={model.id}
                      type="button"
                      onClick={() => onSelectModel(model.id)}
                      className={cn(
                        "flex w-full items-center gap-2.5 rounded-[7px] px-2 py-2 text-left transition-colors hover:bg-accent focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                        selected && "bg-card",
                      )}
                    >
                      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                        <span className="truncate text-[13px] text-foreground">{model.name}</span>
                        {model.description.length > 0 ? (
                          <span className="truncate text-xs text-muted-foreground">
                            {model.description}
                          </span>
                        ) : null}
                      </span>
                      {selected ? <Check className="size-4 shrink-0 text-foreground" /> : null}
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        </div>

        {selectedProvider !== AgentProvider.CUSTOM && (activeAgent?.efforts.length ?? 0) > 0 ? (
          <div className="flex items-center gap-3 border-t border-border px-3.5 py-3">
            <span className="w-12 shrink-0 text-xs text-muted-foreground">Effort</span>
            <ToggleGroup
              type="single"
              aria-label="Reasoning effort"
              value={selectedEffort}
              onValueChange={(next) => {
                if (next.length > 0) {
                  onSelectEffort(next);
                }
              }}
              className="flex-1"
            >
              {(activeAgent?.efforts ?? []).map((effort) => (
                <ToggleGroupItem key={effort.id} value={effort.id} title={effort.description}>
                  {effort.name}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
          </div>
        ) : null}

        <div className="flex items-center gap-2.5 border-t border-border px-3.5 py-2.5 text-xs text-muted-foreground">
          <span className="w-12 shrink-0">Account</span>
          <Select
            value={effectiveProfileId.length > 0 ? effectiveProfileId : DEFAULT_ACCOUNT_SENTINEL}
            onValueChange={(value) =>
              onSelectProfile(value === DEFAULT_ACCOUNT_SENTINEL ? "" : value)
            }
          >
            <SelectTrigger size="sm" aria-label="Account profile" className="h-7 w-44 text-xs">
              <SelectValue />
            </SelectTrigger>
            <SelectContent align="start">
              <SelectItem value={DEFAULT_ACCOUNT_SENTINEL}>Default account</SelectItem>
              {providerAccounts.map((account) => (
                <SelectItem key={account.profileId} value={account.profileId}>
                  {account.name}
                  {account.authReady ? "" : " (auth needed)"}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <span className="flex-1" />
          {quotaPercent !== undefined ? (
            <span className="shrink-0 text-xs text-muted-foreground">
              5h window {quotaPercent.toFixed(0)}% used
            </span>
          ) : null}
        </div>
      </PopoverContent>
    </Popover>
  );
}
