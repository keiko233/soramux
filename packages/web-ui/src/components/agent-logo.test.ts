// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { resolveAgentMark } from "./agent-logo";

describe("resolveAgentMark", () => {
  it.each([
    ["claude_code", "claude"],
    ["registry:claude", "claude"],
    ["codex", "codex"],
    ["registry:opencode", "opencode"],
    ["qwen_code", "qwen"],
    ["registry:gemini-cli", "gemini"],
    ["antigravity", "antigravity"],
    ["agy", "antigravity"],
    ["cursor", "cursor"],
    ["registry:cline", "cline"],
    ["registry:goose", "goose"],
    ["terminal", "terminal"],
  ])("maps %s to %s", (providerId, expected) => {
    expect(resolveAgentMark(providerId)).toBe(expected);
  });

  it("is case-insensitive for registry ids", () => {
    expect(resolveAgentMark("Registry:Goose")).toBe("goose");
  });

  it("falls back to the AgentProvider enum", () => {
    expect(resolveAgentMark(undefined, AgentProvider.CODEX)).toBe("codex");
    expect(resolveAgentMark(undefined, AgentProvider.CURSOR)).toBe("cursor");
  });

  it("returns the letter-tile mark for unknown and custom agents", () => {
    expect(resolveAgentMark("custom:my-helper", AgentProvider.CUSTOM)).toBe("unknown");
    expect(resolveAgentMark(undefined, AgentProvider.UNSPECIFIED)).toBe("unknown");
  });
});
