// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AgentProvider,
  AgentTransport,
  type AgentCapability,
  type EffortOption,
} from "@soramux/proto-ts";
import { Check, ChevronDown, Loader2, RefreshCw } from "lucide-react";
import { useMemo, useState } from "react";
import { useAccounts, useQuotaSnapshots } from "../../../../api/accounts";
import { useRefreshAgentCapabilities } from "../../../../api/cluster";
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
import {
  agentProviderId,
  CUSTOM_COMMAND_PROVIDER_ID,
  isValidCustomModelId,
  isAgentAvailable,
  providerMonogram,
  resolveEffortsForChoice,
  resolvedTransport,
  supportsCustomModelId,
} from "./composer-state";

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
  readonly capability: AgentCapability | undefined;
  readonly capabilityLoading: boolean;
  readonly selectedProviderId: string;
  readonly selectedProvider: AgentProvider;
  readonly selectedModelId: string;
  readonly selectedEffort: string;
  readonly selectedProfileId: string;
  readonly customModelId: string;
  readonly customCommand: string;
  readonly onSelectProvider: (providerId: string) => void;
  readonly onSelectModel: (modelId: string) => void;
  readonly onSelectEffort: (effort: string) => void;
  readonly onSelectProfile: (profileId: string) => void;
  readonly onCustomModelIdChange: (value: string) => void;
  readonly onCustomCommandChange: (command: string) => void;
}

export function AgentModelPicker({
  agents,
  loading,
  capability,
  capabilityLoading,
  selectedProviderId,
  selectedProvider,
  selectedModelId,
  selectedEffort,
  selectedProfileId,
  customModelId,
  customCommand,
  onSelectProvider,
  onSelectModel,
  onSelectEffort,
  onSelectProfile,
  onCustomModelIdChange,
  onCustomCommandChange,
}: AgentModelPickerProps) {
  const [open, setOpen] = useState(false);
  const accountsQuery = useAccounts(selectedProvider);
  const snapshotsQuery = useQuotaSnapshots([]);
  const refreshCapabilities = useRefreshAgentCapabilities();

  const activeAgent = useMemo(
    () => agents.find((agent) => agentProviderId(agent) === selectedProviderId),
    [agents, selectedProviderId],
  );
  const isCustomCommand = selectedProviderId === CUSTOM_COMMAND_PROVIDER_ID;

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
        : ((providerAccounts.find((account) => account.authReady) ?? providerAccounts[0])
            ?.profileId ?? (capability?.profileId.length ? capability.profileId : undefined));
    if (targetAccountId === undefined) {
      return undefined;
    }
    const snapshot = snapshotsQuery.data?.snapshots.find(
      (entry) => entry.profileId === targetAccountId,
    );
    return snapshot === undefined ? undefined : findFiveHourQuota(snapshot.windows);
  }, [capability, effectiveProfileId, providerAccounts, snapshotsQuery.data?.snapshots]);

  const resolvedCapability = capability ?? activeAgent;

  const activeModelName = useMemo(() => {
    if (isCustomCommand) {
      return customCommand.trim() || "Custom command";
    }
    if (selectedModelId.length === 0) {
      return "Agent default";
    }
    return (
      resolvedCapability?.models.find((model) => model.id === selectedModelId)?.name ??
      selectedModelId
    );
  }, [customCommand, isCustomCommand, resolvedCapability, selectedModelId]);

  const activeEffortName = useMemo(() => {
    if (isCustomCommand || selectedEffort.length === 0) {
      return undefined;
    }
    const efforts = resolveEffortsForChoice(resolvedCapability, selectedModelId);
    return (
      efforts.find((effort: EffortOption) => effort.id === selectedEffort)?.name ?? selectedEffort
    );
  }, [isCustomCommand, resolvedCapability, selectedEffort, selectedModelId]);

  const providerDisplayName =
    activeAgent?.displayName || (loading ? "Loading agents…" : "Select agent");

  const transport = resolvedTransport(activeAgent);
  const showCustomModelInput = !isCustomCommand && supportsCustomModelId(activeAgent, transport);
  const customModelInvalid = customModelId.length > 0 && !isValidCustomModelId(customModelId);
  const efforts = resolveEffortsForChoice(resolvedCapability, selectedModelId);
  const models = resolvedCapability?.models ?? [];
  const authRequired = capability?.authRequired ?? false;
  const inFlight = capability?.inFlight ?? false;
  const refreshFailed = refreshCapabilities.isError;
  const refreshError = refreshCapabilities.error;

  const showDefaultModelRow =
    !isCustomCommand &&
    (resolvedCapability === undefined ||
      models.length === 0 ||
      resolvedCapability.defaultModelId.length === 0 ||
      selectedModelId.length === 0);

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-haspopup="dialog"
          aria-expanded={open}
          className="inline-flex h-7 max-w-full items-center gap-1.5 rounded-md px-2 pl-1.5 text-xs text-foreground/90 transition-colors hover:bg-muted hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
        >
          <span className="flex size-4 shrink-0 items-center justify-center rounded-sm bg-primary text-[10px] font-semibold text-primary-foreground">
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
          <ChevronDown className="size-3 shrink-0 text-muted-foreground" />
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
                const providerId = agentProviderId(agent);
                const available = isAgentAvailable(agent);
                const selected = providerId === selectedProviderId;
                const transportLabel = agent.acpAvailable
                  ? "ACP"
                  : agent.defaultTransport === AgentTransport.TERMINAL
                    ? "terminal"
                    : "not installed";
                return (
                  <button
                    key={providerId}
                    type="button"
                    disabled={!available}
                    title={
                      available
                        ? `${agent.displayName}${agent.version ? ` (${agent.version})` : ""}`
                        : agent.installHint.length > 0
                          ? `${agent.displayName}: ${agent.installHint}`
                          : `${agent.displayName} is not installed on this machine`
                    }
                    onClick={() => onSelectProvider(providerId)}
                    className={cn(
                      "flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-xs transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                      selected
                        ? "bg-secondary text-foreground"
                        : "text-foreground/90 hover:bg-muted",
                      !available && "cursor-not-allowed opacity-45 hover:bg-transparent",
                    )}
                  >
                    <span className="flex size-4 shrink-0 items-center justify-center rounded-sm bg-muted text-[10px] font-semibold text-foreground/90">
                      {providerMonogram(agent.provider)}
                    </span>
                    <span className="min-w-0 flex-1 truncate">{agent.displayName}</span>
                    <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
                      {transportLabel}
                    </span>
                  </button>
                );
              })}
              <button
                type="button"
                title="Run any command interactively in a terminal"
                onClick={() => onSelectProvider(CUSTOM_COMMAND_PROVIDER_ID)}
                className={cn(
                  "flex h-7 w-full items-center gap-2 rounded-md px-2 text-left text-xs transition-colors focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                  isCustomCommand
                    ? "bg-secondary text-foreground"
                    : "text-foreground/90 hover:bg-muted",
                )}
              >
                <span className="flex size-4 shrink-0 items-center justify-center rounded-sm bg-muted text-[10px] font-semibold text-foreground/90">
                  {providerMonogram(AgentProvider.CUSTOM)}
                </span>
                <span className="min-w-0 flex-1 truncate">Custom command</span>
                <span className="shrink-0 font-mono text-[10px] text-muted-foreground">
                  terminal
                </span>
              </button>
              {!loading && agents.length === 0 ? (
                <p className="px-2 py-3 text-xs text-muted-foreground">No agents reported.</p>
              ) : null}
            </div>
          </div>

          <div className="p-1.5">
            <div className="px-2 py-1.5 text-[11px] font-medium text-muted-foreground">
              {isCustomCommand ? "Command" : "Model"}
            </div>
            {!isCustomCommand ? (
              <div className="flex items-center gap-2 px-2 pb-1.5">
                <span className="min-w-0 flex-1 text-xs text-muted-foreground">
                  {capabilityLoading
                    ? "Loading profile capabilities…"
                    : authRequired
                      ? "Sign in with the provider CLI, then refresh."
                      : refreshFailed
                        ? "Could not refresh capabilities."
                        : capability?.errorMessage.length
                          ? capability.errorMessage
                          : capability?.profileId.length
                            ? `Profile ${capability.profileId.slice(0, 8)}`
                            : "Default profile"}
                </span>
                <button
                  type="button"
                  aria-label="Refresh agent capabilities"
                  title="Refresh agent capabilities"
                  disabled={refreshCapabilities.isPending || inFlight}
                  onClick={() => {
                    refreshCapabilities.mutate({
                      provider: selectedProvider,
                      providerId: selectedProviderId,
                      profileId: selectedProfileId,
                      force: true,
                    });
                  }}
                  className="flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-muted hover:text-foreground disabled:opacity-50"
                >
                  {refreshCapabilities.isPending || inFlight ? (
                    <Loader2 className="size-3.5 animate-spin" aria-hidden="true" />
                  ) : (
                    <RefreshCw className="size-3.5" aria-hidden="true" />
                  )}
                </button>
              </div>
            ) : null}
            {!isCustomCommand &&
            activeAgent !== undefined &&
            !activeAgent.acpAvailable &&
            activeAgent.defaultTransport !== AgentTransport.TERMINAL ? (
              <p className="px-2 pb-1.5 text-xs leading-relaxed text-warning">
                {activeAgent.installHint.length > 0
                  ? activeAgent.installHint
                  : "No ACP entrypoint resolved. Install an adapter or switch to Terminal mode."}
              </p>
            ) : null}
            {refreshFailed && !authRequired ? (
              <p role="alert" className="px-2 pb-1.5 text-xs text-destructive">
                {refreshError instanceof Error
                  ? refreshError.message
                  : "Could not refresh capabilities."}
              </p>
            ) : null}
            {isCustomCommand ? (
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
                      "flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                      selectedModelId === "" && "bg-muted/70",
                    )}
                  >
                    <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                      <span className="text-[13px] text-foreground">Agent default</span>
                      <span className="text-xs text-muted-foreground">
                        {models.length > 0
                          ? "Let the agent choose its configured default model"
                          : "Model list is reported by the agent over ACP"}
                      </span>
                    </span>
                    {selectedModelId === "" ? (
                      <Check className="size-4 shrink-0 text-foreground" />
                    ) : null}
                  </button>
                ) : null}
                {models.map((model) => {
                  const selected = model.id === selectedModelId;
                  return (
                    <button
                      key={model.id}
                      type="button"
                      onClick={() => onSelectModel(model.id)}
                      className={cn(
                        "flex w-full items-center gap-2.5 rounded-md px-2 py-1.5 text-left transition-colors hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                        selected && "bg-muted/70",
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
                {showCustomModelInput ? (
                  <div className="mt-1 border-t border-border px-2 pt-2 pb-1">
                    <label
                      htmlFor="composer-custom-model"
                      className="text-[11px] font-medium text-muted-foreground"
                    >
                      Custom model ID…
                    </label>
                    <Input
                      id="composer-custom-model"
                      value={customModelId}
                      onChange={(event) => onCustomModelIdChange(event.target.value)}
                      placeholder="e.g. gpt-5.1-codex"
                      aria-invalid={customModelInvalid}
                      className="mt-1 h-8 font-mono text-xs"
                    />
                    {customModelInvalid ? (
                      <p role="alert" className="mt-1 text-xs text-destructive">
                        Must not start with “-”, contain whitespace or control characters.
                      </p>
                    ) : (
                      <p className="mt-1 text-xs text-muted-foreground">
                        Used only when the selected provider runs over PTY.
                      </p>
                    )}
                  </div>
                ) : null}
              </div>
            )}
          </div>
        </div>

        {!isCustomCommand && efforts.length > 0 ? (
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
              {efforts.map((effort) => (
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
