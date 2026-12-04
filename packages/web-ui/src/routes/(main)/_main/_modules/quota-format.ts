// SPDX-License-Identifier: AGPL-3.0-or-later

import type { QuotaSnapshot } from "@soramux/proto-ts";
import { m } from "../../../../paraglide/messages.js";

export type QuotaSourceKind =
  | "oauth"
  | "observed"
  | "local-usage"
  | "api-key"
  | "rate-limited"
  | "unauthenticated"
  | "unavailable";

/**
 * Classifies the daemon's quota `source`/`rate_limited` metadata for display.
 * Rate limiting wins over the underlying source so the badge always explains
 * why the snapshot may be stale.
 */
export function quotaSourceKind(snapshot: QuotaSnapshot): QuotaSourceKind {
  const source = snapshot.source.trim().toLowerCase();
  if (snapshot.rateLimited || source === "rate-limited" || source === "rate_limited") {
    return "rate-limited";
  }
  if (source.includes("oauth") || source === "statusline_hook" || source === "cli_probe") {
    return "oauth";
  }
  if (
    source.includes("jsonl") ||
    source.includes("observed") ||
    source.includes("antigravity-cache")
  ) {
    return "observed";
  }
  if (source === "api-key" || source === "api_key") {
    return "api-key";
  }
  if (source === "unauthenticated") {
    return "unauthenticated";
  }
  if (source === "local-usage" || source === "local_usage" || source === "") {
    return "local-usage";
  }
  return "unavailable";
}

export function quotaSourceLabel(snapshot: QuotaSnapshot): string {
  switch (quotaSourceKind(snapshot)) {
    case "oauth":
      return m.quota_source_oauth();
    case "observed":
      return m.quota_source_observed();
    case "api-key":
      return m.quota_source_api_key();
    case "rate-limited":
      return m.quota_source_rate_limited();
    case "unauthenticated":
      return m.quota_source_unauthenticated();
    case "unavailable":
      return m.quota_source_unavailable();
    case "local-usage":
      return m.quota_source_local_usage();
  }
}

export function quotaCooldownRemainingMs(
  snapshot: Pick<QuotaSnapshot, "nextAllowedProbeUnixMs">,
  nowMs: number,
): number {
  return Math.max(0, Number(snapshot.nextAllowedProbeUnixMs) - nowMs);
}

/** Rounded-up minutes until a cooldown expires (at least one minute). */
export function nextProbeCountdownMinutes(remainingMs: number): number {
  return Math.max(1, Math.ceil(remainingMs / 60_000));
}

export function quotaWindowIsExpired(resetsAtUnixMs: bigint, nowMs: number): boolean {
  return resetsAtUnixMs > 0n && nowMs >= Number(resetsAtUnixMs);
}

/** "Claude Max Subscription" → "Claude Max"; empty when the tier is unknown. */
export function formatSubscriptionTier(tier: string): string {
  return tier.trim().replace(/\s+subscription$/i, "");
}
