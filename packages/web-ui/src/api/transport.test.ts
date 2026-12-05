// SPDX-License-Identifier: AGPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  appendTokenHash,
  readBearerToken,
  resetBearerTokenForTest,
  setBearerToken,
} from "./transport";

afterEach(() => {
  resetBearerTokenForTest();
  vi.unstubAllGlobals();
});

describe("transport token helpers", () => {
  it("reads the bearer token from location.hash and persists it to sessionStorage", () => {
    const store = new Map<string, string>();
    vi.stubGlobal("sessionStorage", {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => {
        store.set(key, value);
      },
    });
    vi.stubGlobal("location", {
      hash: "#token=abc-123",
      origin: "http://127.0.0.1:17443",
    });

    expect(readBearerToken()).toBe("abc-123");
    expect(store.get("soramux:bearer-token")).toBe("abc-123");

    // Subsequent client-side navigation drops the hash, but sessionStorage retains it.
    vi.stubGlobal("location", {
      hash: "",
      origin: "http://127.0.0.1:17443",
    });
    expect(readBearerToken()).toBe("abc-123");
  });

  it("appends token fragments cleanly without duplicating existing hashes", () => {
    expect(appendTokenHash("/settings", "tok")).toBe("/settings#token=tok");
    expect(appendTokenHash("/settings#old", "tok")).toBe("/settings#token=tok");
    expect(appendTokenHash("/settings", undefined)).toBe("/settings");
  });

  it("accepts a WindowBridge token into memory and sessionStorage without a URL fragment", () => {
    const store = new Map<string, string>();
    vi.stubGlobal("sessionStorage", {
      getItem: (key: string) => store.get(key) ?? null,
      setItem: (key: string, value: string) => {
        store.set(key, value);
      },
    });
    vi.stubGlobal("location", {
      hash: "",
      origin: "http://127.0.0.1:17443",
    });

    expect(readBearerToken()).toBeUndefined();
    setBearerToken("bridge-token");
    expect(readBearerToken()).toBe("bridge-token");
    expect(store.get("soramux:bearer-token")).toBe("bridge-token");
    expect(globalThis.location.hash).toBe("");
  });

  it("ignores empty WindowBridge tokens and keeps restricted storage from breaking reads", () => {
    vi.stubGlobal("sessionStorage", {
      getItem: () => {
        throw new Error("storage disabled");
      },
      setItem: () => {
        throw new Error("storage disabled");
      },
    });
    vi.stubGlobal("location", {
      hash: "",
      origin: "http://127.0.0.1:17443",
    });

    setBearerToken("   ");
    expect(readBearerToken()).toBeUndefined();
    setBearerToken("memory-only");
    expect(readBearerToken()).toBe("memory-only");
  });
});
