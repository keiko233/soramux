// @vitest-environment happy-dom
// SPDX-License-Identifier: AGPL-3.0-or-later

import { cleanup, renderHook } from "@testing-library/react";
import { createElement, type ReactNode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SessionPromptProvider, useSessionPromptDispatch } from "./session-prompt-bridge";

afterEach(() => {
  cleanup();
});

describe("SessionPromptProvider", () => {
  it("returns false when ChangesPanel is rendered outside a provider", () => {
    const { result } = renderHook(() => useSessionPromptDispatch());
    expect(result.current("sess-1", "Commit changes")).toBe(false);
  });

  it("uses the in-window dispatcher when provided", () => {
    const dispatch = vi.fn(() => true);
    const wrapper = ({ children }: { readonly children: ReactNode }) =>
      createElement(SessionPromptProvider, { dispatch }, children);
    const { result } = renderHook(() => useSessionPromptDispatch(), { wrapper });
    expect(result.current("sess-1", "Commit changes")).toBe(true);
    expect(dispatch).toHaveBeenCalledWith("sess-1", "Commit changes");
  });
});
