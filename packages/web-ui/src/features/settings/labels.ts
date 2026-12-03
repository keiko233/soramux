// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider, type AgentCapability } from "@soramux/proto-ts";
import { m } from "../../paraglide/messages.js";

export const SETTINGS_PROVIDER_LABEL: Record<AgentProvider, string> = new Proxy(
  {} as Record<AgentProvider, string>,
  {
    get(_target, property) {
      switch (Number(property)) {
        case AgentProvider.CLAUDE_CODE:
          return "Claude Code";
        case AgentProvider.CODEX:
          return "Codex";
        case AgentProvider.ANTIGRAVITY:
          return "Antigravity";
        case AgentProvider.OPENCODE:
          return "OpenCode";
        case AgentProvider.CURSOR:
          return "Cursor";
        case AgentProvider.CUSTOM:
          return m.settings_provider_custom();
        default:
          return m.settings_provider_unknown();
      }
    },
  },
);

/** Catalog rows are named by `provider_id`; display names win when present. */
export function settingsAgentLabel(agent: AgentCapability): string {
  return agent.displayName.length > 0 ? agent.displayName : SETTINGS_PROVIDER_LABEL[agent.provider];
}
