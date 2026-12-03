// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus } from "@soramux/proto-ts";
import { afterEach, describe, expect, it } from "vitest";
import { applyLocaleLocally } from "../../platform/locale";
import { sessionStatusPresentation } from "./session-status";

describe("sessionStatusPresentation", () => {
  afterEach(() => {
    applyLocaleLocally("en");
  });

  it("maps live states to running", () => {
    expect(sessionStatusPresentation(SessionStatus.RUNNING)).toEqual({
      pill: "running",
      label: "Running",
      pulse: true,
    });
    expect(sessionStatusPresentation(SessionStatus.STARTING).pill).toBe("running");
  });

  it("maps asks to pulsing attention and failures to error", () => {
    expect(sessionStatusPresentation(SessionStatus.WAITING_ASK)).toEqual({
      pill: "attention",
      label: "Needs approval",
      pulse: true,
    });
    expect(sessionStatusPresentation(SessionStatus.FAILED)).toEqual({
      pill: "error",
      label: "Error",
      pulse: false,
    });
  });

  it("maps idle and completed sessions to stopped", () => {
    expect(sessionStatusPresentation(SessionStatus.IDLE).label).toBe("Stopped");
    expect(sessionStatusPresentation(SessionStatus.COMPLETED).pill).toBe("stopped");
  });

  it("reflects runtime locale switches", () => {
    const running = sessionStatusPresentation(SessionStatus.RUNNING);
    const waiting = sessionStatusPresentation(SessionStatus.WAITING_ASK);
    expect(running.label).toBe("Running");
    applyLocaleLocally("zh");
    expect(running.label).toBe("运行中");
    expect(waiting.label).toBe("需要批准");
    expect(sessionStatusPresentation(SessionStatus.FAILED).label).toBe("错误");
  });
});
