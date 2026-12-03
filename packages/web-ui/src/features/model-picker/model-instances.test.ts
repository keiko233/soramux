// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AccountProfileSchema,
  AgentCapabilitySchema,
  AgentProvider,
  EffortOptionSchema,
  ModelOptionSchema,
} from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { hiddenModelKey } from "./model-visibility";
import { buildModelInstances, resolveAccountProfileId } from "./model-instances";

function claudeCapability() {
  return create(AgentCapabilitySchema, {
    provider: AgentProvider.CLAUDE_CODE,
    providerId: "claude_code",
    displayName: "Claude Code",
    acpAvailable: true,
    models: [
      create(ModelOptionSchema, {
        id: "opus",
        name: "Claude Opus 5.5",
        shortName: "Opus 5.5",
        defaultEffort: "high",
        supportedEfforts: [
          create(EffortOptionSchema, { id: "low", name: "Low" }),
          create(EffortOptionSchema, { id: "high", name: "High" }),
        ],
      }),
    ],
  });
}

describe("buildModelInstances", () => {
  it("drops models hidden in Settings but keeps the selected one", () => {
    const args = {
      agents: [claudeCapability()],
      profileCapability: undefined,
      accounts: [],
      selectedProviderId: "claude_code",
      selectedProfileId: "",
    };
    const hiddenModels = new Set([hiddenModelKey("claude_code", "", "opus")]);
    const hidden = buildModelInstances({ ...args, hiddenModels, selectedModelId: "other" });
    expect(hidden[0]?.models).toHaveLength(0);
    const kept = buildModelInstances({ ...args, hiddenModels, selectedModelId: "opus" });
    expect(kept[0]?.models).toHaveLength(1);
  });

  it("hides agents that cannot be launched unless selected", () => {
    const missing = create(AgentCapabilitySchema, {
      provider: AgentProvider.OPENCODE,
      providerId: "opencode",
      displayName: "OpenCode",
    });
    const args = { profileCapability: undefined, accounts: [], selectedProfileId: "" };
    const hidden = buildModelInstances({
      ...args,
      agents: [claudeCapability(), missing],
      selectedProviderId: "claude_code",
    });
    expect(hidden.map((instance) => instance.providerId)).toEqual(["claude_code"]);
    const kept = buildModelInstances({
      ...args,
      agents: [claudeCapability(), missing],
      selectedProviderId: "opencode",
    });
    expect(kept).toHaveLength(2);
  });

  it("creates one rail instance per account profile and derives badges", () => {
    const accounts = [
      create(AccountProfileSchema, {
        profileId: "profile-an",
        name: "anthropic work",
        provider: AgentProvider.CLAUDE_CODE,
        shortBadge: "",
      }),
      create(AccountProfileSchema, {
        profileId: "profile-au",
        name: "anthropic personal",
        provider: AgentProvider.CLAUDE_CODE,
        shortBadge: "AU",
      }),
    ];
    const instances = buildModelInstances({
      agents: [claudeCapability()],
      profileCapability: undefined,
      accounts,
      selectedProviderId: "claude_code",
      selectedProfileId: "profile-an",
    });

    expect(instances).toHaveLength(2);
    expect(instances.map((instance) => instance.profileId)).toEqual(["profile-an", "profile-au"]);
    expect(instances[0]?.badge).toBe("AN");
    expect(instances[1]?.badge).toBe("AU");
    expect(instances[0]?.models[0]?.modelShortName).toBe("Opus 5.5");
    expect(instances[0]?.models[0]?.efforts.map((effort) => effort.id)).toEqual(["low", "high"]);
  });

  it("falls back to a single profile-less instance and hides default-only badges", () => {
    const instances = buildModelInstances({
      agents: [claudeCapability()],
      profileCapability: undefined,
      accounts: [
        create(AccountProfileSchema, {
          profileId: "profile-only",
          name: "default",
          provider: AgentProvider.CLAUDE_CODE,
        }),
      ],
      selectedProviderId: "claude_code",
      selectedProfileId: "",
    });
    expect(instances).toHaveLength(1);
    expect(instances[0]?.badge).toBeUndefined();
  });

  it("maps an empty saved profile to the provider's default profile", () => {
    const accounts = [
      create(AccountProfileSchema, {
        profileId: "profile-default",
        name: "default",
        provider: AgentProvider.CLAUDE_CODE,
      }),
      create(AccountProfileSchema, {
        profileId: "profile-work",
        name: "work",
        provider: AgentProvider.CLAUDE_CODE,
      }),
    ];
    const instances = buildModelInstances({
      agents: [claudeCapability()],
      profileCapability: undefined,
      accounts,
      selectedProviderId: "claude_code",
      selectedProfileId: "",
    });

    expect(instances.map((instance) => instance.profileId)).toEqual([
      "profile-default",
      "profile-work",
    ]);
    expect(resolveAccountProfileId(accounts, "")).toBe("profile-default");
    expect(resolveAccountProfileId(accounts, "profile-work")).toBe("profile-work");
    expect(resolveAccountProfileId(accounts, "missing")).toBe("profile-default");
  });

  it("keeps an implicit default instance when no profile is named default", () => {
    const instances = buildModelInstances({
      agents: [claudeCapability()],
      profileCapability: undefined,
      accounts: [
        create(AccountProfileSchema, {
          profileId: "profile-work",
          name: "work",
          provider: AgentProvider.CLAUDE_CODE,
        }),
      ],
      selectedProviderId: "claude_code",
      selectedProfileId: "",
    });

    expect(instances.map((instance) => instance.profileId)).toEqual(["", "profile-work"]);
    expect(instances[0]?.models).toHaveLength(1);
  });
});
