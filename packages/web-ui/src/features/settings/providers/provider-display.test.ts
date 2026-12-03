// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AccountAuthState,
  AccountProfileSchema,
  AccountStatusSchema,
  AgentProvider,
} from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  isHostHomeMode,
  homeDirLabel,
  latestStatusCheckedUnixMs,
  profileProviderId,
  providerStatusSubtitle,
  providerStatusView,
  sortProviderProfiles,
} from "./provider-display";

function profile(args: {
  id: string;
  name: string;
  provider: AgentProvider;
  providerId?: string;
  enabled?: boolean;
  authState?: AccountAuthState;
  authReady?: boolean;
  tier?: string;
  checked?: bigint;
}) {
  return create(AccountProfileSchema, {
    profileId: args.id,
    name: args.name,
    provider: args.provider,
    providerId: args.providerId ?? "",
    enabled: args.enabled ?? true,
    authReady: args.authReady ?? false,
    status:
      args.authState === undefined
        ? undefined
        : create(AccountStatusSchema, {
            profileId: args.id,
            authState: args.authState,
            subscriptionTier: args.tier ?? "",
            identityLabel: "user@example.com",
            lastCheckedUnixMs: args.checked ?? 0n,
          }),
  });
}

describe("providerStatusSubtitle", () => {
  it("formats authenticated tiers, disabled, and error states", () => {
    expect(
      providerStatusSubtitle(
        profile({
          id: "1",
          name: "Codex",
          provider: AgentProvider.CODEX,
          authState: AccountAuthState.AUTHENTICATED,
          tier: "ChatGPT Pro Subscription",
        }),
      ),
    ).toBe("Authenticated · ChatGPT Pro Subscription");
    expect(
      providerStatusSubtitle(
        profile({
          id: "2",
          name: "Cursor",
          provider: AgentProvider.CURSOR,
          enabled: false,
          authState: AccountAuthState.DISABLED,
        }),
      ),
    ).toBe("Disabled");
    expect(
      providerStatusSubtitle(
        profile({
          id: "3",
          name: "Claude",
          provider: AgentProvider.CLAUDE_CODE,
          authState: AccountAuthState.ERROR,
        }),
      ),
    ).toBe("Error");
  });

  it("falls back to authReady when the daemon has no status snapshot", () => {
    expect(
      providerStatusView(
        profile({ id: "4", name: "Claude", provider: AgentProvider.CLAUDE_CODE, authReady: true }),
      ).kind,
    ).toBe("authenticated");
    expect(
      providerStatusView(profile({ id: "5", name: "Claude", provider: AgentProvider.CLAUDE_CODE }))
        .kind,
    ).toBe("unauthenticated");
  });
});

describe("profile ordering and metadata", () => {
  it("derives the provider id fallback from the enum", () => {
    expect(
      profileProviderId(profile({ id: "1", name: "Codex", provider: AgentProvider.CODEX })),
    ).toBe("codex");
    expect(
      profileProviderId(
        profile({
          id: "2",
          name: "Custom",
          provider: AgentProvider.CUSTOM,
          providerId: "custom:my-agent",
        }),
      ),
    ).toBe("custom:my-agent");
  });

  it("sorts deterministically and keeps the newest check timestamp", () => {
    const sorted = sortProviderProfiles([
      profile({ id: "b", name: "Codex B", provider: AgentProvider.CODEX }),
      profile({ id: "a", name: "Codex A", provider: AgentProvider.CODEX }),
      profile({ id: "c", name: "Claude", provider: AgentProvider.CLAUDE_CODE }),
    ]);
    expect(sorted.map((item) => item.profileId)).toEqual(["c", "a", "b"]);
    expect(
      latestStatusCheckedUnixMs([
        profile({
          id: "1",
          name: "A",
          provider: AgentProvider.CODEX,
          authState: AccountAuthState.AUTHENTICATED,
          checked: 100n,
        }),
        profile({
          id: "2",
          name: "B",
          provider: AgentProvider.CODEX,
          authState: AccountAuthState.AUTHENTICATED,
          checked: 900n,
        }),
      ]),
    ).toBe(900);
  });

  it("labels the shared base home per provider", () => {
    expect(homeDirLabel("codex")).toBe("CODEX_HOME path");
    expect(homeDirLabel("claude_code")).toBe("CLAUDE_CONFIG_DIR path");
    expect(homeDirLabel("antigravity")).toBe("GEMINI_HOME path");
    expect(homeDirLabel("opencode")).toBe("XDG_CONFIG_HOME path");
  });
});

describe("isHostHomeMode", () => {
  it("detects an isolated dir equal to the (tilde-expanded) provider home", () => {
    expect(isHostHomeMode("/home/a/.codex", "~/.codex")).toBe(true);
    expect(isHostHomeMode("/home/a/.codex/", "/home/a/.codex")).toBe(true);
    expect(isHostHomeMode("/data/profiles/x", "~/.codex")).toBe(false);
    expect(isHostHomeMode("", "~/.codex")).toBe(false);
    expect(isHostHomeMode("/home/a/.codex", "")).toBe(false);
  });
});
