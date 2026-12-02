// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus } from "@soramux/proto-ts";
import type { StatusTone } from "../../components/ui/status-dot";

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
