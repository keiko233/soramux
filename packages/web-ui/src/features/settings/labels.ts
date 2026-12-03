// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider, type AgentCapability } from "@soramux/proto-ts";

export const SETTINGS_PROVIDER_LABEL: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "Unknown",
  [AgentProvider.CLAUDE_CODE]: "Claude Code",
  [AgentProvider.CODEX]: "Codex",
  [AgentProvider.ANTIGRAVITY]: "Antigravity",
  [AgentProvider.OPENCODE]: "OpenCode",
  [AgentProvider.CURSOR]: "Cursor",
  [AgentProvider.CUSTOM]: "Custom",
};

/** Catalog rows are named by `provider_id`; display names win when present. */
export function settingsAgentLabel(agent: AgentCapability): string {
  return agent.displayName.length > 0 ? agent.displayName : SETTINGS_PROVIDER_LABEL[agent.provider];
}
