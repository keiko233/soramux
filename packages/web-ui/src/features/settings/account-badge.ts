// SPDX-License-Identifier: AGPL-3.0-or-later

const ACCOUNT_BADGE_MAX_CHARS = 4;

/**
 * Normalizes a short badge the same way the daemon does: ASCII alphanumerics
 * only, uppercase, truncated to four characters.
 */
export function normalizeAccountBadge(raw: string): string {
  return [...raw]
    .filter((character) => /[A-Za-z0-9]/.test(character))
    .map((character) => character.toUpperCase())
    .slice(0, ACCOUNT_BADGE_MAX_CHARS)
    .join("");
}

/** Display badge: two characters, falling back to the profile name. */
export function effectiveAccountBadge(shortBadge: string, profileName: string): string {
  const normalized = normalizeAccountBadge(shortBadge);
  if (normalized.length > 0) {
    return normalized.slice(0, 2);
  }
  return normalizeAccountBadge(profileName).slice(0, 2);
}
