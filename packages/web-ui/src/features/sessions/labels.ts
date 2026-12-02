// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider, AgentTransport, SessionStatus, type Session } from "@soramux/proto-ts";
import type { StatusTone } from "../../components/ui/status-dot";

export const PROVIDER_LABEL: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "Unknown",
  [AgentProvider.CLAUDE_CODE]: "Claude Code",
  [AgentProvider.CODEX]: "Codex",
  [AgentProvider.ANTIGRAVITY]: "Antigravity",
  [AgentProvider.OPENCODE]: "OpenCode",
  [AgentProvider.CURSOR]: "Cursor",
  [AgentProvider.CUSTOM]: "Custom",
};

export const STATUS_LABEL: Record<SessionStatus, string> = {
  [SessionStatus.UNSPECIFIED]: "Unknown",
  [SessionStatus.STARTING]: "Starting",
  [SessionStatus.RUNNING]: "Running",
  [SessionStatus.WAITING_ASK]: "Waiting for input",
  [SessionStatus.RATE_LIMITED]: "Rate limited",
  [SessionStatus.PAUSED]: "Paused",
  [SessionStatus.COMPLETED]: "Completed",
  [SessionStatus.FAILED]: "Failed",
  [SessionStatus.STOPPED]: "Stopped",
  [SessionStatus.IDLE]: "Idle",
};

export function statusTone(status: SessionStatus): StatusTone {
  switch (status) {
    case SessionStatus.RUNNING:
      return "running";
    case SessionStatus.WAITING_ASK:
      return "waiting";
    case SessionStatus.RATE_LIMITED:
      return "rate-limited";
    case SessionStatus.FAILED:
      return "failed";
    case SessionStatus.COMPLETED:
      return "completed";
    default:
      return "idle";
  }
}

export function transportLabel(transport: AgentTransport): string {
  return transport === AgentTransport.ACP
    ? "ACP"
    : transport === AgentTransport.PTY
      ? "PTY"
      : "Auto";
}

export function sessionSubtitle(session: Session): string {
  const branch = session.gitBranch.length > 0 ? session.gitBranch : "no branch";
  const location = session.isWorktree ? "worktree" : "workspace";
  return `${branch} · ${location}`;
}
