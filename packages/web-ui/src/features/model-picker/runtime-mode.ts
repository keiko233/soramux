// SPDX-License-Identifier: AGPL-3.0-or-later

import { RuntimeMode } from "@soramux/proto-ts";
import { m } from "../../paraglide/messages.js";

export interface RuntimeModeOption {
  readonly value: RuntimeMode;
  readonly label: () => string;
}

/**
 * The four user-selectable permission policies, in ascending order of trust.
 * `UNSPECIFIED` is intentionally absent: the daemon resolves it to its host
 * default, so the UI always sends a concrete value.
 */
export const RUNTIME_MODE_OPTIONS: readonly RuntimeModeOption[] = [
  { value: RuntimeMode.APPROVAL_REQUIRED, label: () => m.runtime_mode_approval_required() },
  { value: RuntimeMode.AUTO_ACCEPT_EDITS, label: () => m.runtime_mode_auto_accept_edits() },
  { value: RuntimeMode.AUTO, label: () => m.runtime_mode_auto() },
  { value: RuntimeMode.FULL_ACCESS, label: () => m.runtime_mode_full_access() },
];

export function runtimeModeLabel(mode: RuntimeMode): string | undefined {
  return RUNTIME_MODE_OPTIONS.find((option) => option.value === mode)?.label();
}

export function runtimeModeHelp(mode: RuntimeMode): string | undefined {
  switch (mode) {
    case RuntimeMode.APPROVAL_REQUIRED:
      return m.runtime_mode_help_approval_required();
    case RuntimeMode.AUTO_ACCEPT_EDITS:
      return m.runtime_mode_help_auto_accept_edits();
    case RuntimeMode.AUTO:
      return m.runtime_mode_help_auto();
    case RuntimeMode.FULL_ACCESS:
      return m.runtime_mode_help_full_access();
    default:
      return undefined;
  }
}

/** Resolves an `UNSPECIFIED` session mode to the effective host default. */
export function effectiveRuntimeMode(mode: RuntimeMode): RuntimeMode {
  return mode === RuntimeMode.UNSPECIFIED ? RuntimeMode.APPROVAL_REQUIRED : mode;
}

export function isRuntimeMode(value: number): value is RuntimeMode {
  return RUNTIME_MODE_OPTIONS.some((option) => option.value === value);
}
