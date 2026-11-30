import { describe, expect, it } from "vitest";
import { backoffDelay } from "./backoff";

describe("backoffDelay", () => {
  it("returns the base delay at attempt 0 with maximum jitter", () => {
    expect(backoffDelay(0, { random: () => 1 })).toBe(500);
  });

  it("returns half the exponential delay with minimum jitter", () => {
    expect(backoffDelay(0, { random: () => 0 })).toBe(250);
  });

  it("doubles the ceiling on each attempt", () => {
    expect(backoffDelay(1, { random: () => 1 })).toBe(1_000);
    expect(backoffDelay(2, { random: () => 1 })).toBe(2_000);
  });

  it("never exceeds the cap", () => {
    expect(backoffDelay(100, { random: () => 1 })).toBe(30_000);
  });

  it("stays within the equal-jitter window", () => {
    const delay = backoffDelay(3, { random: () => 0.5 });
    expect(delay).toBeGreaterThanOrEqual(2_000);
    expect(delay).toBeLessThanOrEqual(4_000);
  });
});
