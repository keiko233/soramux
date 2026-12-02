// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus } from "@soramux/proto-ts";

export type SessionStatusPill = "running" | "attention" | "stopped" | "error";

export interface SessionStatusPresentation {
  readonly pill: SessionStatusPill;
  readonly label: string;
  readonly pulse: boolean;
}

export function sessionStatusPresentation(status: SessionStatus): SessionStatusPresentation {
  switch (status) {
    case SessionStatus.RUNNING:
    case SessionStatus.STARTING:
      return { pill: "running", label: "Running", pulse: true };
    case SessionStatus.WAITING_ASK:
      return { pill: "attention", label: "Needs approval", pulse: true };
    case SessionStatus.RATE_LIMITED:
      return { pill: "attention", label: "Rate limited", pulse: false };
    case SessionStatus.FAILED:
      return { pill: "error", label: "Error", pulse: false };
    default:
      return { pill: "stopped", label: "Stopped", pulse: false };
  }
}
