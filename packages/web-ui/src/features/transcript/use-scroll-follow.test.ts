// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { isNearBottom } from "./use-scroll-follow";

describe("isNearBottom", () => {
  it("pins at the bottom and within the threshold", () => {
    expect(isNearBottom({ scrollHeight: 1000, scrollTop: 700, clientHeight: 300 })).toBe(true);
    expect(isNearBottom({ scrollHeight: 1000, scrollTop: 654, clientHeight: 300 })).toBe(true);
  });

  it("unpins once the user scrolls further up", () => {
    expect(isNearBottom({ scrollHeight: 1000, scrollTop: 600, clientHeight: 300 })).toBe(false);
  });
});
