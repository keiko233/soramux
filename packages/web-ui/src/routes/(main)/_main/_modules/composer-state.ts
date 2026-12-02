// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider, RuntimeKind, type AgentCapability, type Project } from "@soramux/proto-ts";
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
