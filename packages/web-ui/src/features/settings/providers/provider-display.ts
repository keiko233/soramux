// SPDX-License-Identifier: AGPL-3.0-or-later

import { AccountAuthState, AgentProvider, type AccountProfile } from "@soramux/proto-ts";
import { m } from "../../../paraglide/messages.js";

type ProviderStatusKind = "authenticated" | "unauthenticated" | "disabled" | "error";

export interface ProviderStatusView {
  readonly kind: ProviderStatusKind;
  readonly identity?: string;
  readonly tier?: string;
  readonly errorMessage?: string;
  readonly checked?: boolean;
}

const BUILTIN_PROVIDER_IDS: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "",
  [AgentProvider.CLAUDE_CODE]: "claude_code",
  [AgentProvider.CODEX]: "codex",
  [AgentProvider.ANTIGRAVITY]: "antigravity",
  [AgentProvider.OPENCODE]: "opencode",
  [AgentProvider.CURSOR]: "cursor",
  [AgentProvider.CUSTOM]: "",
};

export function builtinProviderId(provider: AgentProvider): string {
  return BUILTIN_PROVIDER_IDS[provider] ?? "";
}

export function profileProviderId(profile: AccountProfile): string {
  return profile.providerId.length > 0 ? profile.providerId : builtinProviderId(profile.provider);
}

export function profileVersion(profile: AccountProfile): string | undefined {
  const version = profile.status?.binaryVersion.trim() ?? "";
  return version.length > 0 ? version : undefined;
}

export function providerStatusView(profile: AccountProfile): ProviderStatusView {
  const status = profile.status;
  if (!profile.enabled || status?.authState === AccountAuthState.DISABLED) {
    return { kind: "disabled" };
  }
  if (status?.authState === AccountAuthState.ERROR) {
    return {
      kind: "error",
      ...(status.errorMessage.length > 0 ? { errorMessage: status.errorMessage } : {}),
    };
  }
  if (
    status?.authState === AccountAuthState.AUTHENTICATED ||
    (status === undefined && profile.authReady)
  ) {
    return {
      kind: "authenticated",
      ...(status !== undefined && status.identityLabel.length > 0
        ? { identity: status.identityLabel }
        : {}),
      ...(status !== undefined && status.subscriptionTier.length > 0
        ? { tier: status.subscriptionTier }
        : {}),
    };
  }
  return status === undefined
    ? { kind: "unauthenticated", checked: false }
    : { kind: "unauthenticated", checked: true };
}

export function providerStatusSubtitle(profile: AccountProfile): string {
  const view = providerStatusView(profile);
  switch (view.kind) {
    case "authenticated":
      return view.tier === undefined
        ? m.settings_providers_status_authenticated()
        : `${m.settings_providers_status_authenticated()} · ${view.tier}`;
    case "disabled":
      return m.settings_providers_status_disabled();
    case "error":
      return m.settings_providers_status_error();
    case "unauthenticated":
      return m.settings_providers_status_unauthenticated();
  }
}

export function latestStatusCheckedUnixMs(profiles: readonly AccountProfile[]): number | undefined {
  let latest: number | undefined;
  for (const profile of profiles) {
    const checked = profile.status?.lastCheckedUnixMs ?? 0n;
    if (checked <= 0n) {
      continue;
    }
    const value = Number(checked);
    if (!Number.isFinite(value)) {
      continue;
    }
    latest = latest === undefined ? value : Math.max(latest, value);
  }
  return latest;
}

/**
 * Deterministic master-list order: provider, display name, then profile id.
 * Multiple instances of one provider stay adjacent.
 */
export function sortProviderProfiles(profiles: readonly AccountProfile[]): AccountProfile[] {
  return [...profiles].sort((left, right) => {
    if (left.provider !== right.provider) {
      return left.provider - right.provider;
    }
    const byName = left.name.toLocaleLowerCase().localeCompare(right.name.toLocaleLowerCase());
    if (byName !== 0) {
      return byName;
    }
    return left.profileId.localeCompare(right.profileId);
  });
}

/**
 * `undefined` means "render the just-now label"; otherwise the caller formats
 * the returned unit with `Intl.RelativeTimeFormat` for the active locale.
 */
function relativeCheckAge(
  lastCheckedUnixMs: number,
  nowUnixMs: number,
): { readonly value: number; readonly unit: Intl.RelativeTimeFormatUnit } | undefined {
  const elapsedMs = Math.max(0, nowUnixMs - lastCheckedUnixMs);
  if (elapsedMs < 45_000) {
    return undefined;
  }
  const minutes = Math.round(elapsedMs / 60_000);
  if (minutes < 60) {
    return { value: -minutes, unit: "minute" };
  }
  const hours = Math.round(minutes / 60);
  if (hours < 24) {
    return { value: -hours, unit: "hour" };
  }
  return { value: -Math.round(hours / 24), unit: "day" };
}

export function formatRelativeCheck(
  lastCheckedUnixMs: number | undefined,
  nowUnixMs: number,
  locale: string,
): string | undefined {
  if (lastCheckedUnixMs === undefined || lastCheckedUnixMs <= 0) {
    return undefined;
  }
  const relative = relativeCheckAge(lastCheckedUnixMs, nowUnixMs);
  if (relative === undefined) {
    return m.settings_providers_just_now();
  }
  return new Intl.RelativeTimeFormat(locale, { numeric: "auto", style: "short" }).format(
    relative.value,
    relative.unit,
  );
}

/** Provider-specific label for the shared base home directory field. */
export function homeDirLabel(providerId: string): string {
  switch (providerId) {
    case "codex":
      return m.settings_providers_home_codex();
    case "claude_code":
      return m.settings_providers_home_claude();
    case "antigravity":
      return m.settings_providers_home_gemini();
    default:
      return m.settings_providers_home_xdg();
  }
}

export function homeDirPlaceholder(providerId: string): string {
  switch (providerId) {
    case "codex":
      return "~/.codex";
    case "claude_code":
      return "~/.claude";
    case "antigravity":
      return "~/.gemini";
    case "opencode":
      return "~/.config/opencode";
    case "cursor":
      return "~/.cursor";
    default:
      return "~/.config";
  }
}

/**
 * Host mode: the profile's config dir *is* the provider's own home (no isolation). The daemon
 * stores the expanded isolated dir, while `providerHomeDir` may keep a leading `~`.
 */
export function isHostHomeMode(isolatedConfigDir: string, providerHomeDir: string): boolean {
  const isolated = isolatedConfigDir.trim().replace(/\/+$/, "");
  const home = providerHomeDir.trim().replace(/\/+$/, "");
  if (isolated === "" || home === "") {
    return false;
  }
  if (isolated === home) {
    return true;
  }
  return home.startsWith("~/") && isolated.endsWith(home.slice(1));
}
