// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AgentCapabilitySchema,
  AgentTransport,
  AgentProvider,
  EffortOptionSchema,
  ModelOptionSchema,
  ProjectSchema,
  RuntimeKind,
  RuntimeMode,
} from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  buildCreateSessionInput,
  buildTerminalSessionInput,
  CUSTOM_COMMAND_PROVIDER_ID,
  COMPOSER_PREFS_STORAGE_KEY,
  deriveSessionTitle,
  findAgentByProviderId,
  loadComposerPreferences,
  parseMainSearch,
  resolveChoiceForAgent,
  resolveEffortForModelChange,
  resolveEffortsForChoice,
  resolveInitialProviderId,
  resolveProfileChoice,
  resolveSelectedProject,
  saveComposerPreferences,
  isValidCustomModelId,
  supportsCustomModelId,
  updateComposerPreferences,
  type StorageLike,
} from "./composer-state";
import { NO_PROJECT_SENTINEL } from "./project-picker-state";

function makeMemoryStorage(initial: Record<string, string> = {}): StorageLike {
  const map = new Map<string, string>(Object.entries(initial));
  return {
    getItem: (key) => map.get(key) ?? null,
    setItem: (key, value) => {
      map.set(key, value);
    },
  };
}

function makeClaudeCapability(available = true) {
  return create(AgentCapabilitySchema, {
    provider: AgentProvider.CLAUDE_CODE,
    providerId: "claude_code",
    displayName: "Claude Code",
    acpAvailable: available,
    ptyAvailable: available,
    defaultModelId: "sonnet",
    defaultReasoningEffort: "high",
    models: [
      create(ModelOptionSchema, { id: "opus", name: "Opus" }),
      create(ModelOptionSchema, { id: "sonnet", name: "Sonnet" }),
    ],
    efforts: [
      create(EffortOptionSchema, { id: "low", name: "Low" }),
      create(EffortOptionSchema, { id: "high", name: "High" }),
      create(EffortOptionSchema, { id: "max", name: "Max" }),
    ],
  });
}

function makeCodexCapability(available = true) {
  return create(AgentCapabilitySchema, {
    provider: AgentProvider.CODEX,
    providerId: "codex",
    displayName: "Codex CLI",
    acpAvailable: available,
    ptyAvailable: false,
    defaultModelId: "gpt-5-codex",
    defaultReasoningEffort: "medium",
    models: [create(ModelOptionSchema, { id: "gpt-5-codex", name: "GPT-5 Codex" })],
    efforts: [create(EffortOptionSchema, { id: "medium", name: "Medium" })],
  });
}

describe("parseMainSearch & resolveSelectedProject", () => {
  it("parses trimmed search params and omits empty values", () => {
    expect(parseMainSearch({ project: "  p1 ", machine: " build-server ", session: "" })).toEqual({
      project: "p1",
      machine: "build-server",
    });
    expect(parseMainSearch({ project: 123, machine: null })).toEqual({});
  });

  it("picks explicit project, honors scratch sentinel, or defaults to most recently used", () => {
    const older = create(ProjectSchema, {
      projectId: "p-old",
      name: "alpha",
      lastUsedUnixMs: 1_000n,
    });
    const newest = create(ProjectSchema, {
      projectId: "p-new",
      name: "zeta",
      lastUsedUnixMs: 9_000n,
    });
    const projects = [older, newest];

    expect(resolveSelectedProject(projects, undefined)?.projectId).toBe("p-new");
    expect(resolveSelectedProject(projects, "p-old")?.projectId).toBe("p-old");
    expect(resolveSelectedProject(projects, NO_PROJECT_SENTINEL)).toBeUndefined();
    expect(resolveSelectedProject(projects, "missing")?.projectId).toBe("p-new");
    expect(resolveSelectedProject([], undefined)).toBeUndefined();
  });
});

describe("composer last-choice persistence", () => {
  it("persists and restores provider choices cleanly", () => {
    const storage = makeMemoryStorage();
    const initial = loadComposerPreferences(storage);
    expect(initial).toEqual({ byProviderId: {} });

    const updated = updateComposerPreferences(initial, "claude_code", {
      modelId: "opus",
      reasoningEffort: "max",
      profileId: "prof-1",
    });
    saveComposerPreferences(updated, storage);

    const reloaded = loadComposerPreferences(storage);
    expect(reloaded.lastProviderId).toBe("claude_code");
    expect(reloaded.byProviderId["claude_code"]).toEqual({
      modelId: "opus",
      reasoningEffort: "max",
      profileId: "prof-1",
    });
  });

  it("survives corrupt JSON and throwing storage implementations", () => {
    const corrupt = makeMemoryStorage({ [COMPOSER_PREFS_STORAGE_KEY]: "{not-json" });
    expect(loadComposerPreferences(corrupt)).toEqual({ byProviderId: {} });

    const broken: StorageLike = {
      getItem: () => {
        throw new Error("SecurityError");
      },
      setItem: () => {
        throw new Error("QuotaExceededError");
      },
    };
    expect(loadComposerPreferences(broken)).toEqual({ byProviderId: {} });
    expect(() => saveComposerPreferences({ byProviderId: {} }, broken)).not.toThrow();
  });

  it("migrates legacy enum-keyed preferences onto provider ids", () => {
    const storage = makeMemoryStorage({
      [COMPOSER_PREFS_STORAGE_KEY]: JSON.stringify({
        lastProvider: AgentProvider.CODEX,
        byProvider: {
          [String(AgentProvider.CODEX)]: {
            modelId: "gpt-5-codex",
            reasoningEffort: "medium",
            profileId: "prof-codex",
          },
        },
      }),
    });
    const migrated = loadComposerPreferences(storage);
    expect(migrated.lastProviderId).toBe("codex");
    expect(migrated.byProviderId.codex).toEqual({
      modelId: "gpt-5-codex",
      reasoningEffort: "medium",
      profileId: "prof-codex",
    });
  });

  it("falls back to first available provider id and capability defaults when saved choice is stale", () => {
    const claudeUnavailable = makeClaudeCapability(false);
    const codexAvailable = makeCodexCapability(true);

    const prefs = {
      lastProviderId: "claude_code",
      byProviderId: {
        codex: {
          modelId: "removed-model",
          reasoningEffort: "removed-effort",
          profileId: "prof-codex",
        },
      },
    };

    expect(resolveInitialProviderId([claudeUnavailable, codexAvailable], prefs)).toBe("codex");
    expect(resolveChoiceForAgent(codexAvailable, prefs)).toEqual({
      modelId: "gpt-5-codex",
      reasoningEffort: "medium",
      profileId: "prof-codex",
    });
  });

  it("keys custom-agent choices by provider id so sibling custom:* rows do not collide", () => {
    const first = create(AgentCapabilitySchema, {
      provider: AgentProvider.CUSTOM,
      providerId: "custom:agent-one",
      displayName: "Agent One",
      acpAvailable: true,
      models: [create(ModelOptionSchema, { id: "one", name: "One" })],
    });
    const second = create(AgentCapabilitySchema, {
      provider: AgentProvider.CUSTOM,
      providerId: "custom:agent-two",
      displayName: "Agent Two",
      acpAvailable: true,
      models: [create(ModelOptionSchema, { id: "two", name: "Two" })],
    });
    const prefs = {
      byProviderId: {
        "custom:agent-one": { modelId: "one", reasoningEffort: "", profileId: "" },
        "custom:agent-two": { modelId: "two", reasoningEffort: "", profileId: "" },
      },
    };

    expect(findAgentByProviderId([first, second], "custom:agent-two")).toBe(second);
    expect(resolveChoiceForAgent(first, prefs).modelId).toBe("one");
    expect(resolveChoiceForAgent(second, prefs).modelId).toBe("two");
  });

  it("keeps the UI-local custom-command sentinel distinct from catalog rows", () => {
    const custom = create(AgentCapabilitySchema, {
      provider: AgentProvider.CUSTOM,
      providerId: "custom:my-agent",
      displayName: "My Agent",
    });
    expect(findAgentByProviderId([custom], CUSTOM_COMMAND_PROVIDER_ID)).toBeUndefined();
  });
});

describe("profile-scoped model/effort selection", () => {
  it("prefers per-model supported efforts and default effort", () => {
    const agent = create(AgentCapabilitySchema, {
      provider: AgentProvider.CODEX,
      displayName: "Codex",
      acpAvailable: true,
      ptyAvailable: true,
      defaultModelId: "gpt-5-codex",
      defaultReasoningEffort: "medium",
      models: [
        create(ModelOptionSchema, {
          id: "gpt-5-codex",
          name: "GPT-5 Codex",
          defaultEffort: "high",
          supportedEfforts: [
            create(EffortOptionSchema, { id: "medium", name: "Medium" }),
            create(EffortOptionSchema, { id: "high", name: "High" }),
          ],
        }),
      ],
      efforts: [create(EffortOptionSchema, { id: "medium", name: "Medium" })],
    });

    expect(resolveProfileChoice(agent, { byProviderId: {} })).toEqual({
      modelId: "gpt-5-codex",
      reasoningEffort: "high",
      profileId: "",
    });
    expect(resolveEffortsForChoice(agent, "gpt-5-codex").map((effort) => effort.id)).toEqual([
      "medium",
      "high",
    ]);
    expect(resolveEffortsForChoice(agent, "").map((effort) => effort.id)).toEqual(["medium"]);
    expect(resolveEffortForModelChange(agent, "gpt-5-codex", "low")).toBe("high");
    expect(resolveEffortForModelChange(agent, "gpt-5-codex", "medium")).toBe("medium");
  });

  it("falls back to the agent-level effort catalog for a model without one", () => {
    const agent = create(AgentCapabilitySchema, {
      provider: AgentProvider.CLAUDE_CODE,
      models: [create(ModelOptionSchema, { id: "sonnet", name: "Sonnet" })],
      efforts: [create(EffortOptionSchema, { id: "low", name: "Low" })],
    });
    expect(resolveEffortsForChoice(agent, "sonnet").map((effort) => effort.id)).toEqual(["low"]);
  });
});

describe("PTY custom model id validation", () => {
  it("allows custom ids only for providers that resolve to PTY", () => {
    const acpAgent = create(AgentCapabilitySchema, {
      provider: AgentProvider.CLAUDE_CODE,
      acpAvailable: true,
      ptyAvailable: true,
    });
    const ptyAgent = create(AgentCapabilitySchema, {
      provider: AgentProvider.CLAUDE_CODE,
      acpAvailable: false,
      ptyAvailable: true,
    });
    expect(supportsCustomModelId(acpAgent)).toBe(false);
    expect(supportsCustomModelId(ptyAgent)).toBe(true);
    expect(supportsCustomModelId(ptyAgent, AgentTransport.ACP)).toBe(false);
    expect(supportsCustomModelId(undefined)).toBe(false);
  });

  it("rejects leading dashes, ASCII whitespace, and control characters", () => {
    expect(isValidCustomModelId("")).toBe(true);
    expect(isValidCustomModelId("gpt-5.1-codex")).toBe(true);
    expect(isValidCustomModelId("openrouter/anthropic/claude-sonnet")).toBe(true);
    expect(isValidCustomModelId("--dangerously-skip-permissions")).toBe(false);
    expect(isValidCustomModelId("-m")).toBe(false);
    expect(isValidCustomModelId("gpt 5")).toBe(false);
    expect(isValidCustomModelId(" gpt-5 ")).toBe(false);
    expect(isValidCustomModelId("gpt\t5")).toBe(false);
    expect(isValidCustomModelId("gpt\n5")).toBe(false);
    expect(isValidCustomModelId("gpt\u00005")).toBe(false);
  });
});

describe("buildCreateSessionInput", () => {
  it("maps project sessions with worktree, model, effort, account, and runtime", () => {
    const project = create(ProjectSchema, {
      projectId: "proj-1",
      name: "soramux",
      repoRoot: "/home/dev/soramux",
      isGitRepo: true,
    });

    expect(
      buildCreateSessionInput({
        prompt: "  Add inspector pane\nWith tests and docs  ",
        project,
        provider: AgentProvider.CLAUDE_CODE,
        providerId: "claude_code",
        transport: AgentTransport.ACP,
        profileId: "acct-main",
        modelId: "opus",
        reasoningEffort: "high",
        createWorktree: true,
        runtimeKind: RuntimeKind.PODMAN,
        runtimeMode: RuntimeMode.AUTO_ACCEPT_EDITS,
        modeId: "plan",
      }),
    ).toEqual({
      title: "Add inspector pane",
      projectId: "proj-1",
      provider: AgentProvider.CLAUDE_CODE,
      providerId: "claude_code",
      transport: AgentTransport.ACP,
      profileId: "acct-main",
      modelId: "opus",
      reasoningEffort: "high",
      createWorktree: true,
      initialPrompt: "Add inspector pane\nWith tests and docs",
      initialAttachmentIds: [],
      initialResourcePaths: [],
      runtimeKind: RuntimeKind.PODMAN,
      runtimeMode: RuntimeMode.AUTO_ACCEPT_EDITS,
      modeId: "plan",
      customCommand: "",
    });
  });

  it("forces createWorktree=false for scratch (no-project) sessions", () => {
    const payload = buildCreateSessionInput({
      prompt: "Explain Rust lifetimes",
      project: undefined,
      provider: AgentProvider.CODEX,
      providerId: "codex",
      profileId: "",
      modelId: "gpt-5-codex",
      reasoningEffort: "low",
      createWorktree: true,
      runtimeKind: RuntimeKind.HOST,
    });

    expect(payload.projectId).toBe("");
    expect(payload.providerId).toBe("codex");
    expect(payload.createWorktree).toBe(false);
  });

  it("forces createWorktree=false for plain-folder (non-git) projects", () => {
    const payload = buildCreateSessionInput({
      prompt: "Tidy up the sprites",
      project: create(ProjectSchema, {
        projectId: "proj-plain",
        name: "pixi-chip",
        repoRoot: "/home/dev/pixi-chip",
        isGitRepo: false,
      }),
      provider: AgentProvider.CLAUDE_CODE,
      providerId: "claude_code",
      profileId: "",
      modelId: "opus",
      reasoningEffort: "high",
      createWorktree: true,
      runtimeKind: RuntimeKind.HOST,
    });

    expect(payload.projectId).toBe("proj-plain");
    expect(payload.createWorktree).toBe(false);
  });

  it("omits model/effort and passes customCommand for CUSTOM provider", () => {
    const payload = buildCreateSessionInput({
      prompt: "Run shell",
      project: undefined,
      provider: AgentProvider.CUSTOM,
      providerId: "",
      profileId: "",
      modelId: "opus",
      reasoningEffort: "high",
      createWorktree: false,
      runtimeKind: RuntimeKind.HOST,
      customCommand: "  aider --yes  ",
    });

    expect(payload.modelId).toBe("");
    expect(payload.reasoningEffort).toBe("");
    expect(payload.customCommand).toBe("aider --yes");
    expect("transport" in payload).toBe(false);
  });

  it("builds standalone Terminal sessions without prompt, model, or agent provider", () => {
    const payload = buildTerminalSessionInput({
      project: undefined,
      profileId: "prof-codex",
      createWorktree: true,
      runtimeKind: RuntimeKind.HOST,
    });
    expect(payload).toEqual({
      title: "",
      projectId: "",
      provider: AgentProvider.CUSTOM,
      providerId: "terminal",
      transport: AgentTransport.TERMINAL,
      profileId: "prof-codex",
      modelId: "",
      reasoningEffort: "",
      createWorktree: false,
      initialPrompt: "",
      initialAttachmentIds: [],
      initialResourcePaths: [],
      runtimeKind: RuntimeKind.HOST,
      runtimeMode: RuntimeMode.UNSPECIFIED,
      modeId: "",
      customCommand: "",
    });
  });

  it("truncates long prompt titles cleanly", () => {
    const longLine = "a".repeat(80);
    const title = deriveSessionTitle(longLine);
    expect(title.length).toBeLessThanOrEqual(64);
    expect(title.endsWith("…")).toBe(true);
  });
});
