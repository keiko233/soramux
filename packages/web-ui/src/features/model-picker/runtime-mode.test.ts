// SPDX-License-Identifier: AGPL-3.0-or-later

import { RuntimeMode } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  RUNTIME_MODE_OPTIONS,
  effectiveRuntimeMode,
  isRuntimeMode,
  runtimeModeLabel,
} from "./runtime-mode";

describe("runtime mode options", () => {
  it("maps the four selectable policies in ascending order", () => {
    expect(RUNTIME_MODE_OPTIONS.map((option) => option.value)).toEqual([
      RuntimeMode.APPROVAL_REQUIRED,
      RuntimeMode.AUTO_ACCEPT_EDITS,
      RuntimeMode.AUTO,
      RuntimeMode.FULL_ACCESS,
    ]);
    expect(runtimeModeLabel(RuntimeMode.FULL_ACCESS)).toBe("Full access");
    expect(runtimeModeLabel(RuntimeMode.UNSPECIFIED)).toBeUndefined();
  });

  it("resolves UNSPECIFIED to the host default and narrows known values", () => {
    expect(effectiveRuntimeMode(RuntimeMode.UNSPECIFIED)).toBe(RuntimeMode.APPROVAL_REQUIRED);
    expect(effectiveRuntimeMode(RuntimeMode.AUTO)).toBe(RuntimeMode.AUTO);
    expect(isRuntimeMode(RuntimeMode.AUTO)).toBe(true);
    expect(isRuntimeMode(RuntimeMode.UNSPECIFIED)).toBe(false);
    expect(isRuntimeMode(999)).toBe(false);
  });
});
