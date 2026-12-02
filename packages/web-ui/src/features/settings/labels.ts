// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";

export const SETTINGS_PROVIDER_LABEL: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "Unknown",
  [AgentProvider.CLAUDE_CODE]: "Claude Code",
  [AgentProvider.CODEX]: "Codex",
  [AgentProvider.ANTIGRAVITY]: "Antigravity",
  [AgentProvider.OPENCODE]: "OpenCode",
  [AgentProvider.CURSOR]: "Cursor",
  [AgentProvider.CUSTOM]: "Custom",
};

export const SETTINGS_INSTALL_HINT: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "",
  [AgentProvider.CLAUDE_CODE]: "Install `claude-agent-acp` and Claude Code.",
  [AgentProvider.CODEX]: "Install `codex-acp` and the Codex CLI.",
  [AgentProvider.ANTIGRAVITY]: "Install the Antigravity CLI (`agy acp`).",
  [AgentProvider.OPENCODE]: "Install OpenCode; its ACP entrypoint is `opencode acp`.",
  [AgentProvider.CURSOR]: "Install the Cursor ACP adapter.",
  [AgentProvider.CUSTOM]: "Set a custom command for this provider.",
};
