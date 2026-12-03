// SPDX-License-Identifier: AGPL-3.0-or-later

import { AdapterInstallState, AgentProvider, AgentTransport, RuntimeKind } from "@soramux/proto-ts";
import { useNavigate } from "@tanstack/react-router";
import ArrowUp from "~icons/lucide/arrow-up";
import ChevronDown from "~icons/lucide/chevron-down";
import Folder from "~icons/lucide/folder";
import GitBranch from "~icons/lucide/git-branch";
import HardDrive from "~icons/lucide/hard-drive";
import Loader2 from "~icons/lucide/loader-2";
import Monitor from "~icons/lucide/monitor";
import Plus from "~icons/lucide/plus";
import X from "~icons/lucide/x";
import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import {
  useAdapterInstallJob,
  adapterInstallStateLabel,
  isTerminalAdapterInstallState,
  planAdapterPreflight,
  waitForAdapterInstallJob,
} from "../../../../api/adapter-installs";
import {
  useAgentCapabilities,
  useClusterInfo,
  useInstallAgentAdapter,
  useProfileCapabilities,
} from "../../../../api/cluster";
import { describeConnectError } from "../../../../api/errors";
import { useCreateSession } from "../../../../api/sessions";
import { useProjects } from "../../../../api/workspace";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "../../../../components/ui/dropdown-menu";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../../../components/ui/select";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import {
  invalidateAcrossWindows,
  switchClusterAcrossWindows,
} from "../../../../platform/use-window-lifecycle";
import { useWindowHost } from "../../../../platform/window-host-provider";
import { AgentModelPicker } from "./agent-model-picker";
import {
  agentProviderId,
  buildCreateSessionInput,
  buildTerminalSessionInput,
  CUSTOM_COMMAND_PROVIDER_ID,
  findAgentByProviderId,
  isAgentAvailable,
  isValidCustomModelId,
  loadComposerPreferences,
  resolveChoiceForAgent,
  resolveEffortForModelChange,
  resolveProfileChoice,
  resolveInitialProviderId,
  resolveSelectedProject,
  resolvedTransport,
  runtimeLabel,
  saveComposerPreferences,
  supportsCustomModelId,
  updateComposerPreferences,
  type ComposerPreferences,
  type ProviderChoice,
} from "./composer-state";
import { useMainShell } from "./main-shell";
import { m } from "../../../../paraglide/messages.js";

function MachineChip({ name, onClick }: { readonly name: string; readonly onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={m.home_change_machine_aria({ name })}
      className="inline-flex h-6 items-center gap-1.5 rounded-md border border-border px-2 text-xs text-foreground/90 transition-colors hover:border-border/80 hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
    >
      <span className="size-1.5 rounded-full bg-success" aria-hidden="true" />
      <span className="max-w-40 truncate">{name}</span>
      <ChevronDown className="size-3 text-muted-foreground" />
    </button>
  );
}

export function MainHome({
  searchProject,
  searchMachine,
}: {
  readonly searchProject?: string;
  readonly searchMachine?: string;
}) {
  const { openProjectPicker } = useMainShell();
  const { openWindow } = useWindowHost();
  const navigate = useNavigate();

  // Apply `?machine=` when loading or navigating to a URL that targets a specific cluster.
  useEffect(() => {
    if (searchMachine !== undefined) {
      switchClusterAcrossWindows(searchMachine);
    }
  }, [searchMachine]);

  const projects = useProjects();
  const cluster = useClusterInfo();
  const capabilities = useAgentCapabilities();
  const createSession = useCreateSession();
  const installAdapter = useInstallAgentAdapter();

  const agents = useMemo(() => capabilities.data?.agents ?? [], [capabilities.data?.agents]);
  const selectedProject = useMemo(
    () => resolveSelectedProject(projects.data?.projects ?? [], searchProject),
    [projects.data?.projects, searchProject],
  );
  const machine =
    cluster.data?.self?.displayName ||
    cluster.data?.self?.clusterId ||
    selectedProject?.clusterDisplayName ||
    m.common_this_machine();

  const availableRuntimes = useMemo(() => {
    const reported = cluster.data?.availableRuntimes ?? [];
    return reported.length > 0 ? reported : [RuntimeKind.HOST];
  }, [cluster.data?.availableRuntimes]);

  const [preferences, setPreferences] = useState<ComposerPreferences>(() =>
    loadComposerPreferences(),
  );
  const [explicitProviderId, setExplicitProviderId] = useState<string | undefined>(undefined);
  const [customCommand, setCustomCommand] = useState("");
  const [customModelId, setCustomModelId] = useState("");
  const [prompt, setPrompt] = useState("");
  const [createWorktree, setCreateWorktree] = useState(true);
  const [explicitRuntime, setExplicitRuntime] = useState<RuntimeKind | undefined>(undefined);
  const [submitError, setSubmitError] = useState<string | undefined>(undefined);

  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const composingRef = useRef(false);

  const resizeTextarea = (element: HTMLTextAreaElement | null) => {
    if (element === null) {
      return;
    }
    element.style.height = "auto";
    element.style.height = `${Math.min(240, Math.max(96, element.scrollHeight))}px`;
  };

  const selectedProviderId = useMemo(() => {
    if (explicitProviderId !== undefined) {
      const matched = findAgentByProviderId(agents, explicitProviderId);
      if (matched === undefined || isAgentAvailable(matched)) {
        return explicitProviderId;
      }
    }
    return resolveInitialProviderId(agents, preferences);
  }, [agents, explicitProviderId, preferences]);

  const isCustomCommand = selectedProviderId === CUSTOM_COMMAND_PROVIDER_ID;
  const activeAgent = useMemo(
    () => findAgentByProviderId(agents, selectedProviderId),
    [agents, selectedProviderId],
  );
  const selectedProvider = activeAgent?.provider ?? AgentProvider.CUSTOM;

  const selectedProfileId = preferences.byProviderId[selectedProviderId]?.profileId ?? "";
  const profileCapabilities = useProfileCapabilities(
    selectedProvider,
    selectedProviderId,
    selectedProfileId,
  );
  const profileCapability = useMemo(
    () =>
      profileCapabilities.data?.agents.find(
        (agent) => agentProviderId(agent) === selectedProviderId,
      ),
    [profileCapabilities.data?.agents, selectedProviderId],
  );

  const activeChoice = useMemo(
    () => resolveProfileChoice(profileCapability ?? activeAgent, preferences),
    [activeAgent, preferences, profileCapability],
  );

  const customModelActive =
    customModelId.length > 0 &&
    isValidCustomModelId(customModelId) &&
    supportsCustomModelId(activeAgent);
  const effectiveModelId = customModelActive ? customModelId : activeChoice.modelId;
  const installJob = useAdapterInstallJob(selectedProviderId);
  const adapterPreflight = useMemo(
    () =>
      planAdapterPreflight({
        providerId: selectedProviderId,
        resolutionSource: activeAgent?.resolutionSource ?? 0,
        acpAvailable: activeAgent?.acpAvailable ?? false,
        defaultTransport: resolvedTransport(activeAgent),
      }),
    [activeAgent, selectedProviderId],
  );
  const adapterInstallPending =
    installAdapter.isPending ||
    (installJob !== undefined && !isTerminalAdapterInstallState(installJob.state));
  const canUseTerminalMode =
    !isCustomCommand &&
    selectedProviderId.length > 0 &&
    activeAgent !== undefined &&
    !activeAgent.acpAvailable &&
    activeAgent.defaultTransport !== AgentTransport.TERMINAL;

  const selectedRuntime = useMemo(() => {
    if (explicitRuntime !== undefined && availableRuntimes.includes(explicitRuntime)) {
      return explicitRuntime;
    }
    if (
      selectedProject !== undefined &&
      selectedProject.defaultRuntime !== RuntimeKind.UNSPECIFIED &&
      availableRuntimes.includes(selectedProject.defaultRuntime)
    ) {
      return selectedProject.defaultRuntime;
    }
    return availableRuntimes[0] ?? RuntimeKind.HOST;
  }, [availableRuntimes, explicitRuntime, selectedProject]);

  const persistChoice = (providerId: string, nextChoice: ProviderChoice) => {
    setPreferences((current) => {
      const updated = updateComposerPreferences(current, providerId, nextChoice);
      saveComposerPreferences(updated);
      return updated;
    });
  };

  const handleSelectProvider = (providerId: string) => {
    setExplicitProviderId(providerId);
    setCustomModelId("");
    const nextAgent = findAgentByProviderId(agents, providerId);
    const nextChoice = resolveChoiceForAgent(nextAgent, preferences);
    persistChoice(providerId, nextChoice);
  };

  const handleSelectModel = (modelId: string) => {
    setCustomModelId("");
    persistChoice(selectedProviderId, {
      ...activeChoice,
      modelId,
      reasoningEffort: resolveEffortForModelChange(
        profileCapability ?? activeAgent,
        modelId,
        activeChoice.reasoningEffort,
      ),
    });
  };

  const handleSelectEffort = (reasoningEffort: string) => {
    persistChoice(selectedProviderId, { ...activeChoice, reasoningEffort });
  };

  const handleSelectProfile = (profileId: string) => {
    setCustomModelId("");
    persistChoice(selectedProviderId, { ...activeChoice, profileId });
  };

  const canSend =
    prompt.trim().length > 0 &&
    !createSession.isPending &&
    !adapterInstallPending &&
    (activeAgent === undefined || isAgentAvailable(activeAgent)) &&
    (customModelId.length === 0 ||
      (isValidCustomModelId(customModelId) && supportsCustomModelId(activeAgent))) &&
    (!isCustomCommand || customCommand.trim().length > 0) &&
    (isCustomCommand || activeAgent !== undefined);

  const waitForAdapterInstall = async (jobId: string): Promise<void> => {
    const latest = await waitForAdapterInstallJob(selectedProviderId, jobId);
    if (latest.state === AdapterInstallState.FAILED) {
      throw new Error(latest.message || m.error_adapter_install_failed());
    }
  };

  const handleSubmit = async () => {
    if (!canSend) {
      return;
    }
    setSubmitError(undefined);
    if (adapterPreflight.needed && adapterPreflight.request !== undefined) {
      try {
        const response = await installAdapter.mutateAsync(adapterPreflight.request);
        if (response.job === undefined) {
          throw new Error(m.error_adapter_install_job_missing());
        }
        await waitForAdapterInstall(response.job.jobId);
        invalidateAcrossWindows("cluster");
      } catch (error) {
        setSubmitError(describeConnectError(error));
        return;
      }
    }
    const input = buildCreateSessionInput({
      prompt,
      project: selectedProject,
      provider: selectedProvider,
      providerId: selectedProviderId,
      ...(isCustomCommand ? {} : { transport: resolvedTransport(activeAgent) }),
      profileId: activeChoice.profileId,
      modelId: effectiveModelId,
      reasoningEffort: activeChoice.reasoningEffort,
      createWorktree,
      runtimeKind: selectedRuntime,
      customCommand,
    });
    try {
      const created = await createSession.mutateAsync(input);
      setPrompt("");
      if (textareaRef.current !== null) {
        textareaRef.current.style.height = "96px";
      }
      invalidateAcrossWindows("sessions");
      invalidateAcrossWindows("cluster");
      void navigate({
        to: "/session/$sessionId",
        params: { sessionId: created.sessionId },
      });
    } catch (error) {
      setSubmitError(describeConnectError(error));
    }
  };

  const handleStartTerminal = async () => {
    if (!canUseTerminalMode) {
      return;
    }
    setSubmitError(undefined);
    const input = buildTerminalSessionInput({
      project: selectedProject,
      profileId: activeChoice.profileId,
      createWorktree,
      runtimeKind: selectedRuntime,
    });
    try {
      const created = await createSession.mutateAsync(input);
      invalidateAcrossWindows("sessions");
      invalidateAcrossWindows("cluster");
      void navigate({
        to: "/session/$sessionId",
        params: { sessionId: created.sessionId },
      });
    } catch (error) {
      setSubmitError(describeConnectError(error));
    }
  };

  const handleTextareaKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (
      event.key === "Enter" &&
      !event.shiftKey &&
      !event.altKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !composingRef.current &&
      !event.nativeEvent.isComposing &&
      event.keyCode !== 229
    ) {
      event.preventDefault();
      void handleSubmit();
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-6 pt-[18vh] pb-16">
      <div className="flex w-full max-w-composer flex-col items-center">
        {selectedProject === undefined ? (
          <>
            <h1 className="flex flex-wrap items-center justify-center gap-2 text-center text-xl leading-tight font-medium tracking-[-0.02em] sm:text-2xl">
              <span>{m.home_question_prefix()}</span>
              <button
                type="button"
                onClick={() => openProjectPicker("list")}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-border bg-card px-2.5 text-lg font-medium transition-colors hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none sm:text-xl"
                aria-label={m.home_change_machine_aria({ name: machine })}
              >
                <Monitor className="size-4 text-muted-foreground" />
                <span className="max-w-72 truncate">{machine}</span>
                <ChevronDown className="size-3.5 text-muted-foreground" />
              </button>
              <span>{m.home_question_suffix()}</span>
            </h1>
            <p className="mt-2.5 text-center text-xs text-muted-foreground">
              {m.home_ask_hint_prefix()}{" "}
              <button
                type="button"
                onClick={() => openProjectPicker("list")}
                className="text-foreground underline decoration-muted-foreground decoration-dashed underline-offset-4 hover:decoration-foreground"
              >
                {m.home_ask_hint_project()}
              </button>{" "}
              {m.home_ask_hint_or()}{" "}
              <button
                type="button"
                onClick={() => openProjectPicker("browse")}
                className="text-foreground underline decoration-muted-foreground decoration-dashed underline-offset-4 hover:decoration-foreground"
              >
                {m.home_ask_hint_open_folder()}
              </button>{" "}
              {m.home_ask_hint_suffix()}
            </p>
          </>
        ) : (
          <>
            <h1 className="flex flex-wrap items-center justify-center gap-2 text-center text-xl leading-tight font-medium tracking-[-0.02em] sm:text-2xl">
              <span>{m.home_build_prefix()}</span>
              <button
                type="button"
                onClick={() => openProjectPicker("list")}
                className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-border bg-card px-2.5 text-lg font-medium transition-colors hover:bg-muted focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none sm:text-xl"
                aria-label={m.home_change_project_aria({ name: selectedProject.name })}
              >
                <Folder className="size-4 text-muted-foreground" />
                <span className="max-w-72 truncate">{selectedProject.name}</span>
                <ChevronDown className="size-3.5 text-muted-foreground" />
              </button>
              <span>{m.home_build_suffix()}</span>
            </h1>
            <p className="mt-2.5 flex flex-wrap items-center justify-center gap-1.5 text-xs text-muted-foreground">
              <span>{m.home_on()}</span>
              <MachineChip name={machine} onClick={() => openProjectPicker("list")} />
              {selectedProject.repoRoot.length > 0 ? (
                <span
                  className="max-w-md truncate font-mono text-xs text-muted-foreground/80"
                  title={selectedProject.repoRoot}
                >
                  {selectedProject.repoRoot}
                </span>
              ) : null}
            </p>
          </>
        )}

        <div className="mt-6 w-full rounded-xl border border-border bg-card shadow-[0_1px_2px_rgba(0,0,0,0.4),0_8px_24px_rgba(0,0,0,0.25)] transition-colors focus-within:border-ring/60">
          <label htmlFor="main-prompt" className="sr-only">
            {m.home_task_prompt_label()}
          </label>
          <textarea
            ref={textareaRef}
            id="main-prompt"
            rows={3}
            value={prompt}
            onChange={(event) => {
              setPrompt(event.target.value);
              resizeTextarea(event.currentTarget);
            }}
            onKeyDown={handleTextareaKeyDown}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={() => {
              composingRef.current = false;
            }}
            disabled={createSession.isPending}
            placeholder={
              selectedProject === undefined
                ? m.home_prompt_scratch_placeholder()
                : m.home_prompt_project_placeholder()
            }
            className="block min-h-20 max-h-60 w-full resize-none overflow-y-auto bg-transparent px-3.5 pt-3 pb-1 text-sm leading-relaxed text-foreground outline-none placeholder:text-muted-foreground disabled:opacity-60"
          />
          <div className="flex items-center gap-1 px-2.5 pt-2 pb-2.5">
            <Tooltip>
              <TooltipTrigger asChild>
                <span className="inline-flex">
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    aria-label={m.home_attach_files_aria()}
                    disabled
                    className="text-muted-foreground"
                  >
                    <Plus className="size-4" />
                  </Button>
                </span>
              </TooltipTrigger>
              <TooltipContent>{m.home_attachments_soon()}</TooltipContent>
            </Tooltip>

            <AgentModelPicker
              agents={agents}
              loading={capabilities.isPending}
              capability={profileCapability}
              capabilityLoading={profileCapabilities.isPending}
              selectedProviderId={selectedProviderId}
              selectedProvider={selectedProvider}
              selectedModelId={effectiveModelId}
              selectedEffort={activeChoice.reasoningEffort}
              selectedProfileId={activeChoice.profileId}
              customModelId={customModelId}
              customCommand={customCommand}
              onSelectProvider={handleSelectProvider}
              onSelectModel={handleSelectModel}
              onSelectEffort={handleSelectEffort}
              onSelectProfile={handleSelectProfile}
              onCustomModelIdChange={setCustomModelId}
              onCustomCommandChange={setCustomCommand}
            />

            <span className="flex-1" />
            {adapterInstallPending && installJob !== undefined ? (
              <span className="mr-2 flex items-center gap-1.5 text-xs text-muted-foreground">
                <Loader2 className="size-3 animate-spin" />
                <span>{adapterInstallStateLabel(installJob.state)}</span>
              </span>
            ) : null}
            <span className="mr-2 hidden text-xs text-muted-foreground/70 sm:inline">
              {m.home_send_hint()}
            </span>
            <Button
              type="button"
              size="icon-sm"
              aria-label={m.home_send_aria()}
              disabled={!canSend}
              onClick={() => void handleSubmit()}
              className="rounded-full"
            >
              {createSession.isPending ? (
                <Loader2 className="size-4 animate-spin" />
              ) : (
                <ArrowUp className="size-4" />
              )}
            </Button>
          </div>
        </div>

        {submitError !== undefined ? (
          <div
            role="alert"
            className="mt-3 flex w-full items-start gap-2 rounded-xl border border-destructive/30 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive"
          >
            <span className="min-w-0 flex-1">{submitError}</span>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              aria-label={m.home_dismiss_error()}
              onClick={() => setSubmitError(undefined)}
              className="size-5 shrink-0 text-destructive hover:text-destructive"
            >
              <X className="size-3.5" />
            </Button>
          </div>
        ) : null}

        {canUseTerminalMode && activeAgent !== undefined ? (
          <div className="mt-3 flex w-full flex-wrap items-center gap-2 rounded-xl border border-warning/30 bg-warning/10 px-3.5 py-2.5 text-xs leading-relaxed text-warning">
            <span className="min-w-0 flex-1">
              {activeAgent.installHint.length > 0
                ? activeAgent.installHint
                : m.home_missing_adapter({ name: activeAgent.displayName })}
            </span>
            <Button
              type="button"
              size="sm"
              variant="secondary"
              disabled={adapterInstallPending}
              onClick={() => {
                if (adapterPreflight.request === undefined) {
                  return;
                }
                setSubmitError(undefined);
                installAdapter.mutate(adapterPreflight.request, {
                  onError: (error) => setSubmitError(describeConnectError(error)),
                });
              }}
            >
              {adapterInstallPending ? <Loader2 className="size-3.5 animate-spin" /> : null}
              {m.home_install_adapter()}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => void handleStartTerminal()}
            >
              {m.home_switch_terminal()}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() => openWindow({ kind: "settings", path: "/settings/agents" })}
            >
              {m.home_agent_settings()}
            </Button>
          </div>
        ) : null}

        <div className="mt-2.5 flex w-full flex-wrap items-center gap-1.5 px-1 text-xs text-muted-foreground">
          {selectedProject !== undefined && !selectedProject.isGitRepo ? (
            <span
              className="inline-flex h-6 items-center gap-1.5 px-2 text-xs text-muted-foreground"
              title={m.home_worktree_title()}
            >
              <Folder className="size-3.5" />
              <span>{m.home_runs_in_folder()}</span>
            </span>
          ) : null}
          {selectedProject?.isGitRepo === true ? (
            <DropdownMenu>
              <DropdownMenuTrigger asChild>
                <button
                  type="button"
                  className="inline-flex h-6 items-center gap-1.5 rounded-md border border-transparent px-2 text-xs text-muted-foreground transition-colors hover:border-border hover:bg-muted hover:text-foreground focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
                >
                  <GitBranch className="size-3.5" />
                  <span>
                    {createWorktree ? m.home_worktree_new() : m.home_worktree_use_checkout()}
                  </span>
                  <ChevronDown className="size-3" />
                </button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="w-56">
                <DropdownMenuItem onSelect={() => setCreateWorktree(true)}>
                  <GitBranch className="size-3.5" />
                  <span>{m.home_worktree_new()}</span>
                </DropdownMenuItem>
                <DropdownMenuItem onSelect={() => setCreateWorktree(false)}>
                  <Folder className="size-3.5" />
                  <span>{m.home_worktree_use_checkout_long()}</span>
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          ) : null}

          <Select
            value={String(selectedRuntime)}
            onValueChange={(value) => {
              const parsed = Number(value);
              if (Number.isInteger(parsed)) {
                setExplicitRuntime(parsed as RuntimeKind);
              }
            }}
          >
            <SelectTrigger
              size="sm"
              aria-label={m.home_runtime_aria()}
              className="h-6 w-auto gap-1.5 border-transparent bg-transparent px-2 text-xs text-muted-foreground shadow-none hover:border-border hover:bg-muted hover:text-foreground dark:bg-transparent"
            >
              <HardDrive className="size-3.5" />
              <span>{m.home_runtime_label()}</span>
              <SelectValue>{runtimeLabel(selectedRuntime)}</SelectValue>
            </SelectTrigger>
            <SelectContent align="start">
              {availableRuntimes.map((runtime) => (
                <SelectItem key={runtime} value={String(runtime)}>
                  {runtimeLabel(runtime)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>

        {selectedProject === undefined ? (
          <p className={cn("mt-3 text-center text-xs text-muted-foreground/70")}>
            {m.home_scratch_hint({ machine })}
          </p>
        ) : null}
      </div>
    </div>
  );
}
