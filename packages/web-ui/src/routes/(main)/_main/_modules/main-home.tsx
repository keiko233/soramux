// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AdapterInstallState,
  AgentProvider,
  AgentTransport,
  RuntimeKind,
  RuntimeMode,
} from "@soramux/proto-ts";
import { useNavigate } from "@tanstack/react-router";
import ArrowUp from "~icons/lucide/arrow-up";
import ChevronDown from "~icons/lucide/chevron-down";
import Folder from "~icons/lucide/folder";
import GitBranch from "~icons/lucide/git-branch";
import HardDrive from "~icons/lucide/hard-drive";
import Loader2 from "~icons/lucide/loader-2";
import Monitor from "~icons/lucide/monitor";
import X from "~icons/lucide/x";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  useAdapterInstallJob,
  adapterInstallStateLabel,
  isTerminalAdapterInstallState,
  planAdapterPreflight,
  waitForAdapterInstallJob,
} from "../../../../api/adapter-installs";
import { useAccounts } from "../../../../api/accounts";
import {
  useAgentCapabilities,
  useClusterInfo,
  useInstallAgentAdapter,
  useListPeers,
  useProfileCapabilities,
  useRefreshAgentCapabilities,
} from "../../../../api/cluster";
import { describeConnectError } from "../../../../api/errors";
import { useCreateSession } from "../../../../api/sessions";
import { useProjects } from "../../../../api/workspace";
import { AttachmentPreviewDialog } from "../../../../features/composer/attachment-preview-dialog";
import {
  ComposerAttachmentTray,
  type DraftAttachment,
} from "../../../../features/composer/composer-attachment-tray";
import { PromptEditor, type PromptEditorHandle } from "../../../../features/composer/prompt-editor";
import { useComposerAttachments } from "../../../../features/composer/use-composer-attachments";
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
  InteractionModePill,
  RuntimeModeSelect,
  type InteractionMode,
} from "../../../../features/model-picker/composer-controls";
import {
  buildModelInstances,
  resolveAccountProfileId,
} from "../../../../features/model-picker/model-instances";
import { ModelEffortPicker } from "../../../../features/model-picker/model-picker";
import type { ModelChoice } from "../../../../features/model-picker/model-picker-types";
import { useInteractionModeShortcut } from "../../../../features/model-picker/use-interaction-mode-shortcut";
import {
  invalidateAcrossWindows,
  switchClusterAcrossWindows,
} from "../../../../platform/use-window-lifecycle";
import { useWindowHost } from "../../../../platform/window-host-provider";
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
  const peers = useListPeers();
  const capabilities = useAgentCapabilities();
  const createSession = useCreateSession();
  const installAdapter = useInstallAgentAdapter();
  const accounts = useAccounts();
  const refreshCapabilities = useRefreshAgentCapabilities();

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
  const hasRemotePeers = (peers.data?.peers.length ?? 0) > 0;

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
  const draft = useComposerAttachments(prompt, setPrompt);
  const [createWorktree, setCreateWorktree] = useState(true);
  const [explicitRuntime, setExplicitRuntime] = useState<RuntimeKind | undefined>(undefined);
  const [runtimeMode, setRuntimeMode] = useState<RuntimeMode>(RuntimeMode.APPROVAL_REQUIRED);
  const [interactionMode, setInteractionMode] = useState<InteractionMode>("default");
  const [submitError, setSubmitError] = useState<string | undefined>(undefined);

  const editorRef = useRef<PromptEditorHandle>(null);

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
  const enabledAccounts = useMemo(
    () => (accounts.data?.accounts ?? []).filter((account) => account.enabled),
    [accounts.data?.accounts],
  );
  const accountProfiles = useMemo(
    () => enabledAccounts.filter((account) => account.provider === selectedProvider),
    [enabledAccounts, selectedProvider],
  );
  const effectiveSelectedProfileId = resolveAccountProfileId(accountProfiles, selectedProfileId);
  const profileCapabilities = useProfileCapabilities(
    selectedProvider,
    selectedProviderId,
    effectiveSelectedProfileId,
  );
  const profileCapability = useMemo(
    () =>
      profileCapabilities.data?.agents.find(
        (agent) => agentProviderId(agent) === selectedProviderId,
      ),
    [profileCapabilities.data?.agents, selectedProviderId],
  );

  const activeChoice = useMemo(() => {
    const resolved = resolveProfileChoice(profileCapability ?? activeAgent, preferences);
    return resolved.profileId === effectiveSelectedProfileId
      ? resolved
      : { ...resolved, profileId: effectiveSelectedProfileId };
  }, [activeAgent, effectiveSelectedProfileId, preferences, profileCapability]);
  const modelInstances = useMemo(
    () =>
      buildModelInstances({
        agents,
        profileCapability,
        accounts: enabledAccounts,
        selectedProviderId,
        selectedProfileId: activeChoice.profileId,
      }),
    [
      activeChoice.profileId,
      agents,
      enabledAccounts,
      profileCapability,
      selectedProviderId,
    ],
  );
  const selectedInstance = modelInstances.find(
    (instance) =>
      instance.providerId === selectedProviderId && instance.profileId === activeChoice.profileId,
  );
  const selectedModelSource =
    selectedInstance?.models.find((model) => model.modelId === activeChoice.modelId) ??
    selectedInstance?.models[0] ??
    modelInstances.flatMap((instance) => instance.models)[0];
  const selectedEffortName = selectedModelSource?.efforts.find(
    (effort) => effort.id === activeChoice.reasoningEffort,
  )?.name;

  const customModelActive =
    customModelId.length > 0 &&
    isValidCustomModelId(customModelId) &&
    supportsCustomModelId(activeAgent);
  const showCustomModelInput = supportsCustomModelId(activeAgent);
  const customModelInvalid = customModelId.length > 0 && !isValidCustomModelId(customModelId);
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

  const handlePickerSelect = (choice: ModelChoice) => {
    if (choice.providerId !== selectedProviderId) {
      handleSelectProvider(choice.providerId);
    }
    setCustomModelId("");
    persistChoice(choice.providerId, {
      modelId: choice.modelId,
      reasoningEffort: choice.effort,
      profileId: choice.profileId,
    });
  };

  const handleActivateInstance = (providerId: string, profileId: string) => {
    setCustomModelId("");
    if (providerId !== selectedProviderId) {
      setExplicitProviderId(providerId);
    }
    const nextAgent = findAgentByProviderId(agents, providerId);
    const baseChoice =
      providerId === selectedProviderId
        ? activeChoice
        : resolveChoiceForAgent(nextAgent, preferences);
    persistChoice(providerId, { ...baseChoice, profileId });
  };

  useInteractionModeShortcut(interactionMode, setInteractionMode, true);

  const canSend =
    draft.canSubmit &&
    !draft.attachments.some((attachment) => attachment.status === "uploading") &&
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
      runtimeMode,
      modeId: interactionMode === "plan" ? "plan" : "",
      customCommand,
      initialAttachmentIds: draft.attachmentIdsFor(prompt),
      initialResourcePaths: draft.resourcePathsFor(prompt),
    });
    try {
      const created = await createSession.mutateAsync(input);
      setPrompt("");
      draft.reset();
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
      runtimeMode,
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
              {hasRemotePeers ? (
                <>
                  <span>{m.home_on()}</span>
                  <MachineChip name={machine} onClick={() => openProjectPicker("list")} />
                </>
              ) : null}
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
          <span id="main-prompt-label" className="sr-only">
            {m.home_task_prompt_label()}
          </span>
          <ComposerAttachmentTray
            attachments={draft.attachments}
            onPreview={draft.setPreview}
            onInsertRef={(attachment: DraftAttachment) =>
              editorRef.current?.insertAttachment(attachment)
            }
            onRemove={draft.removeAttachment}
            disabled={createSession.isPending}
          />
          <PromptEditor
            ref={editorRef}
            value={prompt}
            onChange={setPrompt}
            attachments={draft.attachments}
            onAttachmentsChange={draft.setAttachments}
            onSubmit={() => void handleSubmit()}
            disabled={createSession.isPending}
            labelledBy="main-prompt-label"
            placeholder={
              selectedProject === undefined
                ? m.home_prompt_scratch_placeholder()
                : m.home_prompt_project_placeholder()
            }
            {...(selectedProject === undefined ? {} : { projectId: selectedProject.projectId })}
            className="rounded-xl"
            footer={
              <>
                <ModelEffortPicker
                  mode="home"
                  instances={modelInstances}
                  selected={{
                    providerId: selectedProviderId,
                    profileId: activeChoice.profileId,
                    modelId: effectiveModelId,
                    effort: activeChoice.reasoningEffort,
                  }}
                  triggerProviderName={activeAgent?.displayName ?? m.composer_select_agent()}
                  triggerProviderId={selectedProviderId}
                  triggerProvider={selectedProvider}
                  triggerBadge={selectedInstance?.badge}
                  triggerModelName={
                    isCustomCommand
                      ? customCommand.trim() || m.composer_custom_command()
                      : (selectedModelSource?.modelName ?? m.composer_agent_default())
                  }
                  triggerEffortName={isCustomCommand ? undefined : selectedEffortName}
                  onSelect={handlePickerSelect}
                  onActivateInstance={handleActivateInstance}
                  onRefresh={() => {
                    refreshCapabilities.mutate({
                      provider: selectedProvider,
                      providerId: selectedProviderId,
                      profileId: activeChoice.profileId,
                      force: true,
                    });
                  }}
                  refreshing={
                    refreshCapabilities.isPending || (profileCapability?.inFlight ?? false)
                  }
                  loading={capabilities.isPending || profileCapabilities.isPending}
                  authHint={
                    profileCapability?.authRequired === true
                      ? m.composer_sign_in_hint()
                      : undefined
                  }
                  emptyHint={
                    profileCapability?.errorMessage.length
                      ? profileCapability.errorMessage
                      : undefined
                  }
                  terminalEntry={
                    canUseTerminalMode
                      ? { active: false, onSelect: () => void handleStartTerminal() }
                      : undefined
                  }
                  customEntry={{
                    active: isCustomCommand,
                    onSelect: () => handleSelectProvider(CUSTOM_COMMAND_PROVIDER_ID),
                  }}
                  customCommandEditor={{
                    value: customCommand,
                    onChange: setCustomCommand,
                    label: m.composer_custom_command_label(),
                    placeholder: m.composer_custom_command_placeholder(),
                    hint: m.composer_custom_command_hint(),
                  }}
                  customModelEditor={
                    showCustomModelInput
                      ? {
                          value: customModelId,
                          onChange: setCustomModelId,
                          label: m.composer_custom_model_label(),
                          placeholder: m.composer_custom_model_placeholder(),
                          hint: m.composer_custom_model_hint(),
                          invalid: customModelInvalid,
                          invalidMessage: m.composer_custom_model_invalid(),
                        }
                      : undefined
                  }
                />

                <span className="flex-1" />
                <InteractionModePill
                  value={interactionMode}
                  onChange={setInteractionMode}
                  defaultAvailable
                  planAvailable
                  disabled={createSession.isPending}
                />
                <RuntimeModeSelect
                  value={runtimeMode}
                  onChange={setRuntimeMode}
                  disabled={createSession.isPending}
                />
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
              </>
            }
          />
        </div>
        <AttachmentPreviewDialog
          preview={draft.preview}
          open={draft.preview !== undefined}
          onOpenChange={(open) => {
            if (!open) {
              draft.setPreview(undefined);
            }
          }}
        />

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
