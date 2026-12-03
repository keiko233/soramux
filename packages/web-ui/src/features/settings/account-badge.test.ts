// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { effectiveAccountBadge, normalizeAccountBadge } from "./account-badge";

describe("normalizeAccountBadge", () => {
  it("keeps only uppercase ASCII alphanumerics and truncates to four", () => {
    expect(normalizeAccountBadge(" ab-12_cd ")).toBe("AB12");
    expect(normalizeAccountBadge("工作 AC")).toBe("AC");
  });

  it("returns an empty string when nothing usable remains", () => {
    expect(normalizeAccountBadge(" -_ ")).toBe("");
  });
});

describe("effectiveAccountBadge", () => {
  it("uses the first two stored characters", () => {
    expect(effectiveAccountBadge("work", "Anthropic")).toBe("WO");
  });

  it("derives from the profile name when no badge is stored", () => {
    expect(effectiveAccountBadge("", "claude work")).toBe("CL");
    expect(effectiveAccountBadge("  ", "工作")).toBe("");
  });
});
