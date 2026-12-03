// SPDX-License-Identifier: AGPL-3.0-or-later

import { TaskWorkState } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { subagentStateDisplay } from "./task-state";

describe("subagentStateDisplay", () => {
  it("marks running and waiting states as non-terminal", () => {
    expect(subagentStateDisplay(TaskWorkState.WORKING).terminal).toBe(false);
    expect(subagentStateDisplay(TaskWorkState.WAITING_ASK).tone).toBe("waiting");
    expect(subagentStateDisplay(TaskWorkState.WAITING_FOR_CHILDREN).terminal).toBe(false);
  });

  it("marks result, failed, and cancelled states as terminal", () => {
    expect(subagentStateDisplay(TaskWorkState.RESULT_AVAILABLE)).toMatchObject({
      tone: "success",
      terminal: true,
    });
    expect(subagentStateDisplay(TaskWorkState.FAILED)).toMatchObject({
      tone: "failed",
      terminal: true,
    });
    expect(subagentStateDisplay(TaskWorkState.CANCELLED)).toMatchObject({
      tone: "muted",
      terminal: true,
    });
  });
});
