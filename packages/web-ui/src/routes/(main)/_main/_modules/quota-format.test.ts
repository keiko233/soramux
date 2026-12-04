// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { QuotaSnapshotSchema } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  formatSubscriptionTier,
  nextProbeCountdownMinutes,
  quotaCooldownRemainingMs,
  quotaSourceKind,
  quotaWindowIsExpired,
} from "./quota-format";

function snapshot(source: string, rateLimited = false) {
  return create(QuotaSnapshotSchema, {
    profileId: "p1",
    source,
    rateLimited,
  });
}

describe("quotaSourceKind", () => {
  it("classifies OAuth and passive observation sources", () => {
    expect(quotaSourceKind(snapshot("claude-oauth"))).toBe("oauth");
    expect(quotaSourceKind(snapshot("oauth_cached"))).toBe("oauth");
    expect(quotaSourceKind(snapshot("codex-jsonl"))).toBe("observed");
    expect(quotaSourceKind(snapshot("antigravity-cache"))).toBe("observed");
  });

  it("classifies honest local/API-key/error sources", () => {
    expect(quotaSourceKind(snapshot("local-usage"))).toBe("local-usage");
    expect(quotaSourceKind(snapshot("api-key"))).toBe("api-key");
    expect(quotaSourceKind(snapshot("unauthenticated"))).toBe("unauthenticated");
    expect(quotaSourceKind(snapshot("unavailable"))).toBe("unavailable");
    expect(quotaSourceKind(snapshot(""))).toBe("local-usage");
  });

  it("prefers the rate-limit badge over the source", () => {
    expect(quotaSourceKind(snapshot("claude-oauth", true))).toBe("rate-limited");
    expect(quotaSourceKind(snapshot("rate-limited"))).toBe("rate-limited");
  });
});

describe("quota cooldowns", () => {
  it("reports zero once the cooldown has elapsed", () => {
    const value = create(QuotaSnapshotSchema, { nextAllowedProbeUnixMs: 10_000n });
    expect(quotaCooldownRemainingMs(value, 12_000)).toBe(0);
    expect(quotaCooldownRemainingMs(value, 7_500)).toBe(2_500);
  });

  it("rounds partial minutes up and never reports less than one", () => {
    expect(nextProbeCountdownMinutes(1)).toBe(1);
    expect(nextProbeCountdownMinutes(60_000)).toBe(1);
    expect(nextProbeCountdownMinutes(60_001)).toBe(2);
  });
});

describe("quotaWindowIsExpired", () => {
  it("treats windows without a reset timestamp as live", () => {
    expect(quotaWindowIsExpired(0n, 1_000)).toBe(false);
  });

  it("expires exactly at the reset time", () => {
    expect(quotaWindowIsExpired(2_000n, 1_999)).toBe(false);
    expect(quotaWindowIsExpired(2_000n, 2_000)).toBe(true);
  });
});

describe("formatSubscriptionTier", () => {
  it("strips the trailing Subscription word", () => {
    expect(formatSubscriptionTier("Claude Max Subscription")).toBe("Claude Max");
    expect(formatSubscriptionTier("Google account")).toBe("Google account");
    expect(formatSubscriptionTier("")).toBe("");
  });
});
