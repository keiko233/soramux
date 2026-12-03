// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AdapterInstallState,
  AgentProvider,
  AgentTransport,
  RuntimeKind,
  RuntimeMode,
  SessionStatus,
  type Session,
} from "@soramux/proto-ts";
import { useNavigate } from "@tanstack/react-router";
import ArrowUp from "~icons/solar/arrow-up-linear";
import Bot from "~icons/solar/bot-linear";
import Check from "~icons/solar/check-linear";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import Download from "~icons/solar/download-minimalistic-linear";
import Folder from "~icons/solar/folder-2-linear";
import FolderPlus from "~icons/solar/folder-plus-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import HardDrive from "~icons/solar/server-minimalistic-linear";
import Layers from "~icons/solar/layers-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Terminal from "~icons/solar/code-square-linear";
import User from "~icons/solar/user-linear";
import X from "~icons/solar/close-linear";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  useAdapterInstallJob,
  adapterInstallStateLabel,
  isTerminalAdapterInstallState,
  planAdapterPreflight,
  waitForAdapterInstallJob,
} from "../../../../api/adapter-installs";
import { useAccounts } from "../../../../api/accounts";
import { usePendingAsks } from "../../../../api/asks";
import {
  useAgentCapabilities,
  useClusterInfo,
  useInstallAgentAdapter,
  useProfileCapabilities,
  useRefreshAgentCapabilities,
} from "../../../../api/cluster";
import { describeConnectError } from "../../../../api/errors";
import { useCreateSession, useSessions } from "../../../../api/sessions";
import { useProjects } from "../../../../api/workspace";
import { AgentLogo } from "../../../../components/agent-logo";
import { Button } from "../../../../components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuTrigger,
} from "../../../../components/ui/dropdown-menu";
import { Kbd } from "../../../../components/ui/kbd";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../../../components/ui/select";
import { AttachmentPreviewDialog } from "../../../../features/composer/attachment-preview-dialog";
import {
  ComposerAttachmentTray,
  type DraftAttachment,
} from "../../../../features/composer/composer-attachment-tray";
import { PromptEditor, type PromptEditorHandle } from "../../../../features/composer/prompt-editor";
import { useComposerAttachments } from "../../../../features/composer/use-composer-attachments";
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
import { sessionStatusPresentation } from "../../../../features/sessions/session-status";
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
      className="inline-flex h-6 items-center gap-1.5 bg-s2 px-2 text-xs font-medium text-tx2 transition-colors hover:bg-s3 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
    >
      <span className="size-1.5 shrink-0 bg-ok" aria-hidden="true" />
      <span className="max-w-40 truncate">{name}</span>
      <ChevronDown className="size-3 shrink-0 text-tx3" />
    </button>
  );
}

function MetaChip({
  icon,
  children,
  title,
}: {
  readonly icon: ReactNode;
  readonly children: ReactNode;
  readonly title?: string;
}) {
  return (
    <span
      className="inline-flex h-6 items-center gap-1.5 bg-s2 px-2 text-xs text-tx2"
      {...(title === undefined ? {} : { title })}
    >
      <span className="text-tx2 [&_svg]:size-3.5">{icon}</span>
      <span className="max-w-72 truncate font-mono text-xs">{children}</span>
    </span>
  );
}

interface AttentionCard {
  readonly session: Session;
  readonly projectName: string;
  readonly agentName: string;
  readonly statusLabel: string;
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

  useEffect(() => {
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if (
        (event.metaKey || event.ctrlKey) &&
        event.key.toLowerCase() === "m" &&
        !event.defaultPrevented
      ) {
        event.preventDefault();
        openProjectPicker("list");
      }
    };
    globalThis.window?.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.window?.removeEventListener("keydown", onKeyDown);
    };
  }, [openProjectPicker]);

  const projects = useProjects();
  const cluster = useClusterInfo();
  const capabilities = useAgentCapabilities();
  const createSession = useCreateSession();
  const installAdapter = useInstallAgentAdapter();
  const accounts = useAccounts();
  const refreshCapabilities = useRefreshAgentCapabilities();
  const sessions = useSessions(true);
  const pendingAsks = usePendingAsks();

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
  const activeAccountProfile =
    accountProfiles.find((profile) => profile.profileId === effectiveSelectedProfileId) ??
    accountProfiles.find((profile) => profile.name === "default") ??
    accountProfiles[0];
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
    [activeChoice.profileId, agents, enabledAccounts, profileCapability, selectedProviderId],
  );
  const selectedInstance = modelInstances.find(
    (instance) =>
      instance.providerId === selectedProviderId && instance.profileId === activeChoice.profileId,
  );
  const selectedModelSource =
    activeChoice.modelId.length === 0
      ? undefined
      : (selectedInstance?.models.find((model) => model.modelId === activeChoice.modelId) ??
        selectedInstance?.models[0] ??
        modelInstances.flatMap((instance) => instance.models)[0]);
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

  const projectBranch = useMemo(() => {
    if (selectedProject === undefined) {
      return undefined;
    }
    const matching = (sessions.data?.sessions ?? [])
      .filter(
        (session) =>
          session.projectId === selectedProject.projectId && session.gitBranch.length > 0,
      )
      .sort((left, right) => Number(right.updatedUnixMs - left.updatedUnixMs));
    return matching[0]?.gitBranch;
  }, [selectedProject, sessions.data?.sessions]);

  const pendingAskSessionIds = useMemo(
    () => new Set((pendingAsks.data?.asks ?? []).map((ask) => ask.sessionId)),
    [pendingAsks.data?.asks],
  );
  const attentionCards = useMemo<readonly AttentionCard[]>(() => {
    const projectNames = new Map(
      (projects.data?.projects ?? []).map((project) => [project.projectId, project.name]),
    );
    return (sessions.data?.sessions ?? [])
      .filter(
        (session) =>
          pendingAskSessionIds.has(session.sessionId) ||
          session.status === SessionStatus.WAITING_ASK,
      )
      .sort((left, right) => Number(right.updatedUnixMs - left.updatedUnixMs))
      .slice(0, 4)
      .map((session) => ({
        session,
        projectName: projectNames.get(session.projectId) ?? m.sidebar_no_project_group(),
        agentName:
          agents.find((agent) => agentProviderId(agent) === session.providerId)?.displayName ??
          session.providerId,
        statusLabel: pendingAskSessionIds.has(session.sessionId)
          ? m.session_status_needs_approval()
          : sessionStatusPresentation(session.status).label,
      }));
  }, [agents, pendingAskSessionIds, projects.data?.projects, sessions.data?.sessions]);

  const firstRun = !projects.isPending && (projects.data?.projects.length ?? 0) === 0;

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

  const handleSelectAccount = (profileId: string) => {
    setCustomModelId("");
    persistChoice(selectedProviderId, { ...activeChoice, profileId });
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

  const renderPicker = (variant: "agent" | "model", enableShortcut: boolean) => (
    <ModelEffortPicker
      mode="home"
      triggerVariant={variant}
      enableShortcut={enableShortcut}
      showFavorites={variant === "model"}
      instances={modelInstances}
      selected={{
        providerId: selectedProviderId,
        profileId: activeChoice.profileId,
        modelId: effectiveModelId,
        effort: activeChoice.reasoningEffort,
      }}
      triggerProviderName={
        isCustomCommand
          ? m.composer_custom_command()
          : (activeAgent?.displayName ?? m.composer_select_agent())
      }
      triggerProviderId={selectedProviderId}
      triggerProvider={selectedProvider}
      triggerBadge={selectedInstance?.badge}
      triggerModelName={
        isCustomCommand
          ? customCommand.trim() || m.composer_custom_command()
          : customModelActive
            ? customModelId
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
      refreshing={refreshCapabilities.isPending || (profileCapability?.inFlight ?? false)}
      loading={capabilities.isPending || profileCapabilities.isPending}
      authHint={profileCapability?.authRequired === true ? m.composer_sign_in_hint() : undefined}
      emptyHint={
        profileCapability?.errorMessage.length ? profileCapability.errorMessage : undefined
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
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <header className="flex h-12 shrink-0 items-center gap-2 bg-side px-4">
        <span className="text-[13px] text-tx3">{m.session_new()}</span>
        <span className="flex-1" />
        {selectedProject === undefined ? (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => openWindow({ kind: "settings", path: "/settings/agents" })}
          >
            <Bot className="size-3.5" />
            {m.home_agent_settings()}
          </Button>
        ) : (
          <button
            type="button"
            onClick={() => openProjectPicker("list")}
            className="inline-flex h-6 items-center gap-2 px-2 text-xs text-tx3 transition-colors hover:bg-s2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
          >
            {m.home_switch_machine()}
            <Kbd>⌘M</Kbd>
          </button>
        )}
      </header>

      <div className="flex min-h-0 flex-1 flex-col items-center overflow-y-auto px-8 pt-[72px] pb-16">
        <div className="flex w-full max-w-[760px] flex-col gap-5">
          {selectedProject === undefined ? (
            <>
              <div className="flex flex-col gap-2">
                <h1 className="text-[32px] leading-10 font-semibold tracking-[-0.02em] text-foreground">
                  {m.home_empty_title()}
                </h1>
                <p className="text-sm leading-[22px] text-tx2 text-pretty">
                  {m.home_ask_hint_prefix()}{" "}
                  <button
                    type="button"
                    onClick={() => openProjectPicker("list")}
                    className="inline-flex h-5 items-center px-1 -mx-1 text-ac transition-colors hover:bg-s3 hover:text-ac-hi focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                  >
                    {m.home_ask_hint_project()}
                  </button>{" "}
                  {m.home_ask_hint_or()}{" "}
                  <button
                    type="button"
                    onClick={() => openProjectPicker("browse")}
                    className="inline-flex h-5 items-center px-1 -mx-1 text-ac transition-colors hover:bg-s3 hover:text-ac-hi focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                  >
                    {m.home_ask_hint_open_folder()}
                  </button>{" "}
                  {m.home_ask_hint_suffix()}
                </p>
              </div>

              {adapterInstallPending && installJob !== undefined && activeAgent !== undefined ? (
                <div className="flex items-center gap-2.5 bg-s2 px-3 py-2" role="status">
                  <Download className="size-4 shrink-0 text-ac" aria-hidden="true" />
                  <span className="min-w-0 flex-1 text-[13px] font-medium text-foreground">
                    {m.home_adapter_preparing({ name: activeAgent.displayName })}
                  </span>
                  <span className="shrink-0 text-xs tabular-nums text-tx2">
                    {adapterInstallStateLabel(installJob.state)}
                  </span>
                </div>
              ) : null}

              <div className="flex flex-wrap items-center gap-2">
                <MachineChip name={machine} onClick={() => openProjectPicker("list")} />
                <button
                  type="button"
                  onClick={() => openProjectPicker("list")}
                  className="inline-flex h-6 items-center gap-1.5 bg-s2 px-2 text-xs font-medium text-tx2 transition-colors hover:bg-s3 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                >
                  <Folder className="size-3.5" />
                  {m.sidebar_no_project_group()}
                  <ChevronDown className="size-3 text-tx3" />
                </button>
                <span className="text-xs text-tx3">{m.home_scratch_hint({ machine })}</span>
              </div>
            </>
          ) : (
            <>
              <h1 className="flex flex-wrap items-center gap-3 text-[32px] leading-10 font-semibold tracking-[-0.02em] text-foreground">
                <span>{m.home_build_prefix()}</span>
                <button
                  type="button"
                  onClick={() => openProjectPicker("list")}
                  aria-label={m.home_change_project_aria({ name: selectedProject.name })}
                  className="text-[32px] leading-10 font-semibold tracking-[-0.02em] underline decoration-[var(--tx3)] decoration-2 underline-offset-[6px] transition-colors hover:decoration-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                >
                  {selectedProject.name}
                </button>
                <span>{m.home_build_suffix()}</span>
              </h1>

              {adapterInstallPending && installJob !== undefined && activeAgent !== undefined ? (
                <div className="flex items-center gap-2.5 bg-s2 px-3 py-2" role="status">
                  <Download className="size-4 shrink-0 text-ac" aria-hidden="true" />
                  <span className="min-w-0 flex-1 text-[13px] font-medium text-foreground">
                    {m.home_adapter_preparing({ name: activeAgent.displayName })}
                  </span>
                  <span className="shrink-0 text-xs tabular-nums text-tx2">
                    {adapterInstallStateLabel(installJob.state)}
                  </span>
                </div>
              ) : null}

              <div className="flex flex-wrap items-center gap-2">
                <MachineChip name={machine} onClick={() => openProjectPicker("list")} />
                {selectedProject.repoRoot.length > 0 ? (
                  <MetaChip icon={<Folder />} title={selectedProject.repoRoot}>
                    {selectedProject.repoRoot}
                  </MetaChip>
                ) : null}
                {projectBranch !== undefined ? (
                  <MetaChip icon={<GitBranch />} title={projectBranch}>
                    {projectBranch}
                  </MetaChip>
                ) : null}
              </div>
            </>
          )}

          <div className="w-full bg-s1 transition-[background-color,box-shadow] focus-within:bg-s2 focus-within:shadow-[inset_0_-2px_0_var(--ac)]">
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
              minHeightClassName="min-h-24"
              footer={
                <>
                  {renderPicker("agent", false)}
                  {renderPicker("model", true)}
                  {accountProfiles.length > 0 ? (
                    <DropdownMenu>
                      <DropdownMenuTrigger asChild>
                        <button
                          type="button"
                          aria-label={m.composer_account_profile_aria()}
                          className="inline-flex h-6 max-w-full items-center gap-1.5 bg-s2 px-2 text-xs font-medium text-tx2 transition-colors hover:bg-s3 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                        >
                          <User className="size-3.5 shrink-0" />
                          <span className="max-w-32 truncate">
                            {activeAccountProfile?.name || m.composer_default_account()}
                          </span>
                          <ChevronDown className="size-3 shrink-0 text-tx3" />
                        </button>
                      </DropdownMenuTrigger>
                      <DropdownMenuContent align="start" side="top" className="w-56">
                        <DropdownMenuLabel>{m.composer_account()}</DropdownMenuLabel>
                        {accountProfiles.map((profile) => (
                          <DropdownMenuItem
                            key={profile.profileId}
                            onSelect={() => handleSelectAccount(profile.profileId)}
                          >
                            <User className="size-3.5 text-tx2" />
                            <span className="min-w-0 flex-1 truncate">
                              {profile.name || profile.profileId}
                            </span>
                            {profile.profileId === effectiveSelectedProfileId ? (
                              <Check className="size-3.5 shrink-0" />
                            ) : null}
                          </DropdownMenuItem>
                        ))}
                      </DropdownMenuContent>
                    </DropdownMenu>
                  ) : null}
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
                  <span className="flex-1" />
                  <span className="hidden text-xs text-tx3 sm:inline">{m.home_send_hint()}</span>
                  <Button
                    type="button"
                    variant="primary"
                    size="icon"
                    aria-label={m.home_send_aria()}
                    disabled={!canSend}
                    onClick={() => void handleSubmit()}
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
              className="flex w-full items-start gap-2 bg-err-soft px-3 py-2 text-xs text-err"
            >
              <span className="min-w-0 flex-1">{submitError}</span>
              <Button
                type="button"
                variant="ghost"
                size="icon-xs"
                aria-label={m.home_dismiss_error()}
                onClick={() => setSubmitError(undefined)}
                className="size-5 shrink-0 text-err hover:text-err"
              >
                <X className="size-3.5" />
              </Button>
            </div>
          ) : null}

          {canUseTerminalMode && activeAgent !== undefined ? (
            <div className="flex w-full flex-wrap items-center gap-2 bg-s2 px-3 py-2 text-xs leading-relaxed">
              <span className="min-w-0 flex-1 text-warn">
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

          <div className="flex flex-wrap items-center justify-between gap-2 px-1">
            <div className="flex flex-wrap items-center gap-2">
              {selectedProject !== undefined && !selectedProject.isGitRepo ? (
                <span
                  className="inline-flex h-6 items-center gap-1.5 bg-s2 px-2 text-xs text-tx3"
                  title={m.home_worktree_title()}
                >
                  <Folder className="size-3.5" />
                  {m.home_runs_in_folder()}
                </span>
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
                  className="h-6 w-auto gap-1.5 bg-s2 px-2 text-xs font-medium text-tx2 shadow-none hover:bg-s3 hover:text-foreground focus-visible:bg-s3 dark:bg-s2"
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

              {selectedProject?.isGitRepo === true ? (
                <DropdownMenu>
                  <DropdownMenuTrigger asChild>
                    <button
                      type="button"
                      className="inline-flex h-6 items-center gap-1.5 bg-s2 px-2 text-xs font-medium text-tx2 transition-colors hover:bg-s3 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                    >
                      <GitBranch className="size-3.5" />
                      <span>
                        {createWorktree ? m.home_worktree_new() : m.home_worktree_use_checkout()}
                      </span>
                      <ChevronDown className="size-3 text-tx3" />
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
            </div>
            {canUseTerminalMode ? (
              <Button
                type="button"
                variant="ghost"
                size="sm"
                onClick={() => void handleStartTerminal()}
              >
                <Terminal className="size-3.5" />
                {m.home_switch_terminal()}
              </Button>
            ) : null}
          </div>

          {attentionCards.length > 0 ? (
            <div className="mt-5 flex flex-col gap-2.5">
              <div className="flex items-center gap-2">
                <span className="text-[11px] leading-4 font-semibold tracking-[0.06em] text-warn uppercase">
                  {m.home_needs_attention()}
                </span>
                <span className="inline-flex h-4 min-w-4 items-center justify-center bg-s3 px-1 text-[11px] leading-none font-medium tabular-nums text-warn">
                  {attentionCards.length}
                </span>
              </div>
              <div className="grid grid-cols-[repeat(auto-fit,minmax(min(300px,100%),1fr))] gap-3">
                {attentionCards.map((card) => (
                  <div key={card.session.sessionId} className="flex items-center gap-3 bg-s1 p-3">
                    <span className="flex size-7 shrink-0 items-center justify-center bg-s3">
                      <AgentLogo
                        provider={card.session.provider}
                        providerId={card.session.providerId}
                        className="size-[18px]"
                      />
                    </span>
                    <div className="flex min-w-0 flex-1 flex-col">
                      <span className="truncate text-[13px] leading-5 font-medium text-foreground">
                        {card.session.title || card.session.sessionId}
                      </span>
                      <span className="truncate text-xs text-tx3">
                        {m.home_attention_meta({
                          project: card.projectName,
                          agent: card.agentName,
                          status: card.statusLabel,
                        })}
                      </span>
                    </div>
                    <Button
                      type="button"
                      size="sm"
                      onClick={() =>
                        void navigate({
                          to: "/session/$sessionId",
                          params: { sessionId: card.session.sessionId },
                        })
                      }
                    >
                      {m.home_review()}
                    </Button>
                  </div>
                ))}
              </div>
            </div>
          ) : null}

          {firstRun ? (
            <div className="flex flex-col gap-2.5 pt-1">
              <span className="text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase">
                {m.home_get_set_up()}
              </span>
              <div className="grid grid-cols-[repeat(auto-fit,minmax(min(220px,100%),1fr))] gap-3">
                <button
                  type="button"
                  onClick={() => openProjectPicker("list")}
                  className="flex flex-col gap-2 bg-s1 p-3.5 text-left text-foreground transition-colors hover:bg-s2 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                >
                  <FolderPlus className="size-5 text-ac" />
                  <span className="text-[13px] font-medium">{m.home_open_project()}</span>
                  <span className="text-xs leading-[18px] text-tx3">
                    {m.home_open_project_hint()}
                  </span>
                </button>
                <button
                  type="button"
                  onClick={() => openWindow({ kind: "settings", path: "/settings/agents" })}
                  className="flex flex-col gap-2 bg-s1 p-3.5 text-left text-foreground transition-colors hover:bg-s2 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                >
                  <Bot className="size-5 text-ac" />
                  <span className="text-[13px] font-medium">{m.home_add_agent()}</span>
                  <span className="text-xs leading-[18px] text-tx3">{m.home_add_agent_hint()}</span>
                </button>
                <button
                  type="button"
                  onClick={() => openWindow({ kind: "settings", path: "/settings/peers" })}
                  className="flex flex-col gap-2 bg-s1 p-3.5 text-left text-foreground transition-colors hover:bg-s2 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                >
                  <Layers className="size-5 text-ac" />
                  <span className="text-[13px] font-medium">{m.home_pair_machine()}</span>
                  <span className="text-xs leading-[18px] text-tx3">
                    {m.home_pair_machine_hint()}
                  </span>
                </button>
              </div>
            </div>
          ) : null}
        </div>
      </div>
    </div>
  );
}
