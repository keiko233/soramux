// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus } from "@soramux/proto-ts";
import { m } from "../../paraglide/messages.js";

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
      return {
        pill: "running",
        get label() {
          return m.session_status_running();
        },
        pulse: true,
      };
    case SessionStatus.WAITING_ASK:
      return {
        pill: "attention",
        get label() {
          return m.session_status_needs_approval();
        },
        pulse: true,
      };
    case SessionStatus.RATE_LIMITED:
      return {
        pill: "attention",
        get label() {
          return m.session_status_rate_limited();
        },
        pulse: false,
      };
    case SessionStatus.FAILED:
      return {
        pill: "error",
        get label() {
          return m.session_status_error();
        },
        pulse: false,
      };
    default:
      return {
        pill: "stopped",
        get label() {
          return m.session_status_stopped();
        },
        pulse: false,
      };
  }
}
