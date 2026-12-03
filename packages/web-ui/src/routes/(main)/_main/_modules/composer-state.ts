// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AgentProvider,
  AgentTransport,
  RuntimeKind,
  RuntimeMode,
  type AgentCapability,
  type EffortOption,
  type Project,
} from "@soramux/proto-ts";
import { NO_PROJECT_SENTINEL } from "./project-picker-state";
import { m } from "../../../../paraglide/messages.js";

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
  /** Last selected canonical provider id (or the UI-local custom-command sentinel). */
  readonly lastProviderId?: string;
  /** Saved model/effort/profile choice per canonical provider id. */
  readonly byProviderId: Readonly<Record<string, ProviderChoice>>;
}

/** UI-local picker option: runs an arbitrary command interactively in a PTY. */
export const CUSTOM_COMMAND_PROVIDER_ID = "__custom_command__";

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export interface CreateSessionInput {
  readonly title: string;
  readonly projectId: string;
  readonly provider: AgentProvider;
  readonly providerId: string;
  readonly transport?: AgentTransport;
  readonly profileId: string;
  readonly modelId: string;
  readonly reasoningEffort: string;
  readonly createWorktree: boolean;
  readonly initialPrompt: string;
  readonly initialAttachmentIds: string[];
  readonly initialResourcePaths: string[];
  readonly runtimeKind: RuntimeKind;
  readonly runtimeMode: RuntimeMode;
  readonly modeId: string;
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
  return (
    agent.acpAvailable || agent.ptyAvailable || agent.defaultTransport === AgentTransport.TERMINAL
  );
}

/**
 * Canonical `provider_id` for a catalog row. Falls back to the built-in id for
 * older daemons that only set the enum.
 */
export function agentProviderId(agent: AgentCapability): string {
  if (agent.providerId.length > 0) {
    return agent.providerId;
  }
  switch (agent.provider) {
    case AgentProvider.CLAUDE_CODE:
      return "claude_code";
    case AgentProvider.CODEX:
      return "codex";
    case AgentProvider.ANTIGRAVITY:
      return "antigravity";
    case AgentProvider.OPENCODE:
      return "opencode";
    case AgentProvider.CURSOR:
      return "cursor";
    default:
      return "";
  }
}

export function findAgentByProviderId(
  agents: readonly AgentCapability[],
  providerId: string,
): AgentCapability | undefined {
  return agents.find((agent) => agentProviderId(agent) === providerId);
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
  if (agent.defaultTransport !== AgentTransport.UNSPECIFIED) {
    return agent.defaultTransport;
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

export function runtimeLabel(runtime: RuntimeKind): string {
  switch (runtime) {
    case RuntimeKind.HOST:
      return m.composer_runtime_host();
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
      return m.composer_runtime_host();
  }
}

function knownProviderIdForEnum(value: unknown): string | undefined {
  switch (value) {
    case AgentProvider.CLAUDE_CODE:
      return "claude_code";
    case AgentProvider.CODEX:
      return "codex";
    case AgentProvider.ANTIGRAVITY:
      return "antigravity";
    case AgentProvider.OPENCODE:
      return "opencode";
    case AgentProvider.CURSOR:
      return "cursor";
    default:
      return undefined;
  }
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
    return { byProviderId: {} };
  }
  try {
    const raw = storage.getItem(COMPOSER_PREFS_STORAGE_KEY);
    if (raw === null || raw.length === 0) {
      return { byProviderId: {} };
    }
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed)) {
      return { byProviderId: {} };
    }
    const byProviderId: Record<string, ProviderChoice> = {};
    if (isRecord(parsed.byProvider)) {
      for (const [key, entry] of Object.entries(parsed.byProvider)) {
        if (!isRecord(entry)) {
          continue;
        }
        // Legacy preference keys were the numeric `AgentProvider` enum.
        const migratedKey = knownProviderIdForEnum(Number(key)) ?? key;
        byProviderId[migratedKey] = {
          modelId: typeof entry.modelId === "string" ? entry.modelId : "",
          reasoningEffort: typeof entry.reasoningEffort === "string" ? entry.reasoningEffort : "",
          profileId: typeof entry.profileId === "string" ? entry.profileId : "",
        };
      }
    }
    if (isRecord(parsed.byProviderId)) {
      for (const [key, entry] of Object.entries(parsed.byProviderId)) {
        if (!isRecord(entry)) {
          continue;
        }
        byProviderId[key] = {
          modelId: typeof entry.modelId === "string" ? entry.modelId : "",
          reasoningEffort: typeof entry.reasoningEffort === "string" ? entry.reasoningEffort : "",
          profileId: typeof entry.profileId === "string" ? entry.profileId : "",
        };
      }
    }
    const lastProviderId =
      trimmedParam(parsed.lastProviderId) ?? knownProviderIdForEnum(parsed.lastProvider);
    return {
      ...(lastProviderId === undefined ? {} : { lastProviderId }),
      byProviderId,
    };
  } catch {
    return { byProviderId: {} };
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
  providerId: string,
  choice: ProviderChoice,
): ComposerPreferences {
  return {
    lastProviderId: providerId,
    byProviderId: {
      ...preferences.byProviderId,
      [providerId]: choice,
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
  const saved = preferences.byProviderId[agentProviderId(agent)];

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
  const saved = preferences.byProviderId[agentProviderId(agent)];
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

export function resolveInitialProviderId(
  agents: readonly AgentCapability[],
  preferences: ComposerPreferences,
): string {
  if (preferences.lastProviderId !== undefined) {
    const savedAgent = findAgentByProviderId(agents, preferences.lastProviderId);
    if (savedAgent !== undefined && isAgentAvailable(savedAgent)) {
      return agentProviderId(savedAgent);
    }
  }
  const firstAvailable = agents.find((agent) => isAgentAvailable(agent));
  if (firstAvailable !== undefined) {
    return agentProviderId(firstAvailable);
  }
  return agents[0] === undefined ? "" : agentProviderId(agents[0]);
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
  readonly providerId: string;
  readonly transport?: AgentTransport;
  readonly profileId: string;
  readonly modelId: string;
  readonly reasoningEffort: string;
  readonly createWorktree: boolean;
  readonly runtimeKind: RuntimeKind;
  readonly runtimeMode?: RuntimeMode;
  readonly modeId?: string;
  readonly customCommand?: string;
  readonly initialAttachmentIds?: readonly string[];
  readonly initialResourcePaths?: readonly string[];
}): CreateSessionInput {
  const trimmedPrompt = args.prompt.trim();
  const isCustom = args.provider === AgentProvider.CUSTOM;
  return {
    title: deriveSessionTitle(trimmedPrompt),
    projectId: args.project?.projectId ?? "",
    provider: args.provider,
    providerId: args.providerId,
    ...(args.transport === undefined ? {} : { transport: args.transport }),
    profileId: args.profileId,
    modelId: isCustom ? "" : args.modelId,
    reasoningEffort: isCustom ? "" : args.reasoningEffort,
    // Worktrees need git: plain-folder projects always run in the folder itself.
    createWorktree: args.project?.isGitRepo === true && args.createWorktree,
    initialPrompt: trimmedPrompt,
    initialAttachmentIds: [...(args.initialAttachmentIds ?? [])],
    initialResourcePaths: [...(args.initialResourcePaths ?? [])],
    runtimeKind: args.runtimeKind,
    runtimeMode: args.runtimeMode ?? RuntimeMode.UNSPECIFIED,
    modeId: args.modeId ?? "",
    customCommand: isCustom ? (args.customCommand ?? "").trim() : "",
  };
}

/**
 * Builds a standalone Terminal session in the chosen project/worktree. Terminal
 * sessions carry no prompt and no model/effort; an optional profile only scopes
 * the shell's auth/config environment (ADR 0010 §5.1).
 */
export function buildTerminalSessionInput(args: {
  readonly project: Project | undefined;
  readonly providerId?: string;
  readonly profileId: string;
  readonly createWorktree: boolean;
  readonly runtimeKind: RuntimeKind;
  readonly runtimeMode?: RuntimeMode;
  readonly modeId?: string;
}): CreateSessionInput {
  return {
    title: "",
    projectId: args.project?.projectId ?? "",
    provider: AgentProvider.CUSTOM,
    providerId: args.providerId ?? "terminal",
    transport: AgentTransport.TERMINAL,
    profileId: args.profileId,
    modelId: "",
    reasoningEffort: "",
    createWorktree: args.project?.isGitRepo === true && args.createWorktree,
    initialPrompt: "",
    initialAttachmentIds: [],
    initialResourcePaths: [],
    runtimeKind: args.runtimeKind,
    runtimeMode: args.runtimeMode ?? RuntimeMode.UNSPECIFIED,
    modeId: args.modeId ?? "",
    customCommand: "",
  };
}
