// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AgentProvider,
  AgentTransport,
  RuntimeKind,
  type AgentCapability,
  type EffortOption,
  type Project,
} from "@soramux/proto-ts";
import { NO_PROJECT_SENTINEL } from "./project-picker-state";

export const COMPOSER_PREFS_STORAGE_KEY = "soramux:composer-preferences";

export interface MainSearch {
  readonly session?: string;
  readonly project?: string;
  readonly machine?: string;
}

export interface ProviderChoice {
  readonly modelId: string;
  readonly reasoningEffort: string;
  readonly profileId: string;
}

export interface ComposerPreferences {
  readonly lastProvider?: AgentProvider;
  readonly byProvider: Readonly<Record<string, ProviderChoice>>;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export interface CreateSessionInput {
  readonly title: string;
  readonly projectId: string;
  readonly provider: AgentProvider;
  readonly profileId: string;
  readonly modelId: string;
  readonly reasoningEffort: string;
  readonly createWorktree: boolean;
  readonly initialPrompt: string;
  readonly runtimeKind: RuntimeKind;
  readonly customCommand: string;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function trimmedParam(value: unknown): string | undefined {
  if (typeof value !== "string") {
    return undefined;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
}

export function parseMainSearch(search: Record<string, unknown>): MainSearch {
  const session = trimmedParam(search.session);
  const project = trimmedParam(search.project);
  const machine = trimmedParam(search.machine);
  return {
    ...(session === undefined ? {} : { session }),
    ...(project === undefined ? {} : { project }),
    ...(machine === undefined ? {} : { machine }),
  };
}

/**
 * Resolves the active project for Home from URL search state and the daemon's
 * project list. `project=none` explicitly selects scratch (no-project) mode;
 * otherwise defaults to the most recently used project (`lastUsedUnixMs` desc).
 */
export function resolveSelectedProject(
  projects: readonly Project[],
  searchProject: string | undefined,
): Project | undefined {
  if (searchProject === NO_PROJECT_SENTINEL) {
    return undefined;
  }
  if (searchProject !== undefined && searchProject.length > 0) {
    const matched = projects.find((project) => project.projectId === searchProject);
    if (matched !== undefined) {
      return matched;
    }
  }
  if (projects.length === 0) {
    return undefined;
  }
  const sorted = [...projects].sort((left, right) => {
    if (left.lastUsedUnixMs !== right.lastUsedUnixMs) {
      return left.lastUsedUnixMs > right.lastUsedUnixMs ? -1 : 1;
    }
    return left.name.localeCompare(right.name);
  });
  return sorted[0];
}

export function isAgentAvailable(agent: AgentCapability): boolean {
  return agent.acpAvailable || agent.ptyAvailable;
}

/**
 * The transport the daemon will use for a new session when the caller leaves
 * `transport` unspecified: ACP whenever the provider advertises an ACP
 * entrypoint, otherwise PTY.
 */
export function resolvedTransport(agent: AgentCapability | undefined): AgentTransport {
  if (agent === undefined) {
    return AgentTransport.ACP;
  }
  return agent.acpAvailable ? AgentTransport.ACP : AgentTransport.PTY;
}

export function supportsCustomModelId(
  agent: AgentCapability | undefined,
  transport: AgentTransport = resolvedTransport(agent),
): boolean {
  return agent !== undefined && transport === AgentTransport.PTY;
}

/**
 * Mirrors `is_valid_option_value` on the daemon: model ids reach provider
 * argv/config and must not begin with `-`, contain ASCII whitespace, or
 * contain control characters.
 */
export function isValidCustomModelId(value: string): boolean {
  if (value.length === 0) {
    return true;
  }
  if (value.trim() !== value) {
    return false;
  }
  return (
    !value.startsWith("-") &&
    !/\s/u.test(value) &&
    !Array.from(value).some((character) => {
      const codePoint = character.codePointAt(0) ?? 0;
      return codePoint <= 0x1f || (codePoint >= 0x7f && codePoint <= 0x9f);
    })
  );
}

export function providerMonogram(provider: AgentProvider): string {
  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return "C";
    case AgentProvider.CODEX:
      return "X";
    case AgentProvider.ANTIGRAVITY:
      return "A";
    case AgentProvider.OPENCODE:
      return "O";
    case AgentProvider.CURSOR:
      return "Cu";
    case AgentProvider.CUSTOM:
      return ">";
    default:
      return "?";
  }
}

export function runtimeLabel(runtime: RuntimeKind): string {
  switch (runtime) {
    case RuntimeKind.HOST:
      return "Host";
    case RuntimeKind.PODMAN:
      return "Podman";
    case RuntimeKind.DOCKER:
      return "Docker";
    case RuntimeKind.APPLE_CONTAINER:
      return "Apple Container";
    case RuntimeKind.WSL:
      return "WSL";
    case RuntimeKind.WIN_SANDBOX:
      return "Windows Sandbox";
    case RuntimeKind.KUBERNETES:
      return "Kubernetes";
    default:
      return "Host";
  }
}

function isKnownProvider(value: unknown): value is AgentProvider {
  return (
    value === AgentProvider.CLAUDE_CODE ||
    value === AgentProvider.CODEX ||
    value === AgentProvider.ANTIGRAVITY ||
    value === AgentProvider.OPENCODE ||
    value === AgentProvider.CURSOR ||
    value === AgentProvider.CUSTOM
  );
}

function defaultStorage(): StorageLike | undefined {
  try {
    return globalThis.localStorage;
  } catch {
    return undefined;
  }
}

export function loadComposerPreferences(
  storage: StorageLike | undefined = defaultStorage(),
): ComposerPreferences {
  if (storage === undefined) {
    return { byProvider: {} };
  }
  try {
    const raw = storage.getItem(COMPOSER_PREFS_STORAGE_KEY);
    if (raw === null || raw.length === 0) {
      return { byProvider: {} };
    }
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed)) {
      return { byProvider: {} };
    }
    const lastProvider = isKnownProvider(parsed.lastProvider) ? parsed.lastProvider : undefined;
    const byProvider: Record<string, ProviderChoice> = {};
    if (isRecord(parsed.byProvider)) {
      for (const [key, entry] of Object.entries(parsed.byProvider)) {
        if (!isRecord(entry)) {
          continue;
        }
        byProvider[key] = {
          modelId: typeof entry.modelId === "string" ? entry.modelId : "",
          reasoningEffort: typeof entry.reasoningEffort === "string" ? entry.reasoningEffort : "",
          profileId: typeof entry.profileId === "string" ? entry.profileId : "",
        };
      }
    }
    return {
      ...(lastProvider === undefined ? {} : { lastProvider }),
      byProvider,
    };
  } catch {
    return { byProvider: {} };
  }
}

export function saveComposerPreferences(
  preferences: ComposerPreferences,
  storage: StorageLike | undefined = defaultStorage(),
): void {
  if (storage === undefined) {
    return;
  }
  try {
    storage.setItem(COMPOSER_PREFS_STORAGE_KEY, JSON.stringify(preferences));
  } catch {
    // Storage may be unavailable or full in private browsing / non-browser hosts.
  }
}

export function updateComposerPreferences(
  preferences: ComposerPreferences,
  provider: AgentProvider,
  choice: ProviderChoice,
): ComposerPreferences {
  return {
    lastProvider: provider,
    byProvider: {
      ...preferences.byProvider,
      [String(provider)]: choice,
    },
  };
}

export function resolveChoiceForAgent(
  agent: AgentCapability | undefined,
  preferences: ComposerPreferences,
): ProviderChoice {
  if (agent === undefined) {
    return { modelId: "", reasoningEffort: "", profileId: "" };
  }
  const saved = preferences.byProvider[String(agent.provider)];

  const hasSavedModel =
    saved !== undefined &&
    (saved.modelId === "" || agent.models.some((model) => model.id === saved.modelId));
  const modelId = hasSavedModel ? saved.modelId : agent.defaultModelId;

  const hasSavedEffort =
    saved !== undefined &&
    (saved.reasoningEffort === "" ||
      agent.efforts.some((effort) => effort.id === saved.reasoningEffort));
  const reasoningEffort = hasSavedEffort ? saved.reasoningEffort : agent.defaultReasoningEffort;

  return {
    modelId,
    reasoningEffort,
    profileId: saved?.profileId ?? "",
  };
}

/**
 * Resolves a saved choice against a profile-scoped capability record. The
 * selected model drives the available effort list (`supportedEfforts`), with
 * the agent-level `efforts` list used only when no model is selected.
 */
export function resolveProfileChoice(
  agent: AgentCapability | undefined,
  preferences: ComposerPreferences,
): ProviderChoice {
  if (agent === undefined) {
    return { modelId: "", reasoningEffort: "", profileId: "" };
  }
  const saved = preferences.byProvider[String(agent.provider)];
  const hasSavedModel =
    saved !== undefined &&
    (saved.modelId === "" || agent.models.some((model) => model.id === saved.modelId));
  const modelId = hasSavedModel ? saved.modelId : agent.defaultModelId;

  const selectedModel =
    modelId.length > 0 ? agent.models.find((model) => model.id === modelId) : undefined;
  const efforts = resolveEffortsForChoice(agent, modelId);
  const defaultEffort =
    selectedModel !== undefined && selectedModel.defaultEffort.length > 0
      ? selectedModel.defaultEffort
      : agent.defaultReasoningEffort;
  const hasSavedEffort =
    saved !== undefined &&
    (saved.reasoningEffort === "" || efforts.some((effort) => effort.id === saved.reasoningEffort));
  const chosenEffort = hasSavedEffort ? saved.reasoningEffort : defaultEffort;
  const reasoningEffort =
    chosenEffort.length === 0 || efforts.some((effort) => effort.id === chosenEffort)
      ? chosenEffort
      : (efforts[0]?.id ?? "");

  return {
    modelId,
    reasoningEffort,
    profileId: saved?.profileId ?? "",
  };
}

/**
 * Picks the effort to carry over when the model changes: keep the current
 * effort when the new model supports it, otherwise use the model default (or
 * its first advertised effort).
 */
export function resolveEffortForModelChange(
  agent: AgentCapability | undefined,
  modelId: string,
  currentEffort: string,
): string {
  const efforts = resolveEffortsForChoice(agent, modelId);
  if (efforts.some((effort) => effort.id === currentEffort)) {
    return currentEffort;
  }
  const model = agent?.models.find((option) => option.id === modelId);
  const defaultEffort =
    model !== undefined && model.defaultEffort.length > 0
      ? model.defaultEffort
      : (agent?.defaultReasoningEffort ?? "");
  return efforts.some((effort) => effort.id === defaultEffort)
    ? defaultEffort
    : (efforts[0]?.id ?? "");
}

export function resolveEffortsForChoice(
  agent: AgentCapability | undefined,
  modelId: string,
  fallbackEfforts: readonly EffortOption[] = [],
): readonly EffortOption[] {
  if (agent === undefined) {
    return [];
  }
  if (modelId.length === 0) {
    return agent.efforts.length > 0 ? agent.efforts : fallbackEfforts;
  }
  const model = agent.models.find((option) => option.id === modelId);
  return model !== undefined && model.supportedEfforts.length > 0
    ? model.supportedEfforts
    : agent.efforts;
}

export function resolveInitialProvider(
  agents: readonly AgentCapability[],
  preferences: ComposerPreferences,
): AgentProvider {
  if (preferences.lastProvider !== undefined) {
    const savedAgent = agents.find((agent) => agent.provider === preferences.lastProvider);
    if (savedAgent !== undefined && isAgentAvailable(savedAgent)) {
      return savedAgent.provider;
    }
  }
  const firstAvailable = agents.find((agent) => isAgentAvailable(agent));
  if (firstAvailable !== undefined) {
    return firstAvailable.provider;
  }
  return agents[0]?.provider ?? AgentProvider.CLAUDE_CODE;
}

export function deriveSessionTitle(prompt: string): string {
  const firstLine =
    prompt
      .split(/\r?\n/)
      .map((line) => line.trim())
      .find((line) => line.length > 0) ?? "";
  const collapsed = firstLine.replace(/\s+/g, " ");
  if (collapsed.length <= 64) {
    return collapsed;
  }
  return `${collapsed.slice(0, 63).trimEnd()}…`;
}

export function buildCreateSessionInput(args: {
  readonly prompt: string;
  readonly project: Project | undefined;
  readonly provider: AgentProvider;
  readonly profileId: string;
  readonly modelId: string;
  readonly reasoningEffort: string;
  readonly createWorktree: boolean;
  readonly runtimeKind: RuntimeKind;
  readonly customCommand?: string;
}): CreateSessionInput {
  const trimmedPrompt = args.prompt.trim();
  const isCustom = args.provider === AgentProvider.CUSTOM;
  return {
    title: deriveSessionTitle(trimmedPrompt),
    projectId: args.project?.projectId ?? "",
    provider: args.provider,
    profileId: args.profileId,
    modelId: isCustom ? "" : args.modelId,
    reasoningEffort: isCustom ? "" : args.reasoningEffort,
    // Worktrees need git: plain-folder projects always run in the folder itself.
    createWorktree: args.project?.isGitRepo === true && args.createWorktree,
    initialPrompt: trimmedPrompt,
    runtimeKind: args.runtimeKind,
    customCommand: isCustom ? (args.customCommand ?? "").trim() : "",
  };
}
