// SPDX-License-Identifier: AGPL-3.0-or-later

import { TaskWorkState } from "@soramux/proto-ts";
import { m } from "../../paraglide/messages.js";

export type SubagentTone = "running" | "waiting" | "success" | "failed" | "muted";

export interface SubagentStateDisplay {
  readonly label: string;
  readonly tone: SubagentTone;
  readonly terminal: boolean;
}

export function subagentStateDisplay(state: TaskWorkState): SubagentStateDisplay {
  switch (state) {
    case TaskWorkState.WORKING:
      return { label: m.subagent_chip_working(), tone: "running", terminal: false };
    case TaskWorkState.WAITING_ASK:
      return { label: m.subagent_chip_waiting_ask(), tone: "waiting", terminal: false };
    case TaskWorkState.WAITING_FOR_CHILDREN:
      return { label: m.subagent_chip_waiting_children(), tone: "waiting", terminal: false };
    case TaskWorkState.RESULT_AVAILABLE:
      return { label: m.subagent_chip_result(), tone: "success", terminal: true };
    case TaskWorkState.FAILED:
      return { label: m.subagent_chip_failed(), tone: "failed", terminal: true };
    case TaskWorkState.CANCELLED:
      return { label: m.subagent_cancelled(), tone: "muted", terminal: true };
    default:
      return { label: m.common_unknown(), tone: "muted", terminal: false };
  }
}
