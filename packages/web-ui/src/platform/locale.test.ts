// SPDX-License-Identifier: AGPL-3.0-or-later

import { afterEach, describe, expect, it } from "vitest";
import {
  applyLocaleLocally,
  getActiveLocale,
  isSupportedLocale,
  SUPPORTED_LOCALES,
  switchLocaleAcrossWindows,
} from "./locale";

describe("locale runtime", () => {
  afterEach(() => {
    applyLocaleLocally("en");
  });

  it("exposes supported locales and validates locale tags", () => {
    expect(SUPPORTED_LOCALES).toEqual(["en", "zh"]);
    expect(isSupportedLocale("en")).toBe(true);
    expect(isSupportedLocale("zh")).toBe(true);
    expect(isSupportedLocale("fr")).toBe(false);
  });

  it("switches locales locally and ignores unsupported values", () => {
    expect(getActiveLocale()).toBe("en");
    expect(applyLocaleLocally("fr")).toBe(false);
    expect(getActiveLocale()).toBe("en");

    expect(applyLocaleLocally("zh")).toBe(true);
    expect(getActiveLocale()).toBe("zh");
    expect(applyLocaleLocally("zh")).toBe(false);
  });

  it("publishes locale changes via switchLocaleAcrossWindows", () => {
    expect(switchLocaleAcrossWindows("zh")).toBe(true);
    expect(getActiveLocale()).toBe("zh");
    expect(switchLocaleAcrossWindows("zh")).toBe(false);
  });
});
