// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
  extractInspectorPromptForSession,
  SessionInspectorPane,
  type SessionInspectorPaneProps,
} from "./session-inspector-pane";

describe("SessionInspectorPane", () => {
  it("exports the mountable inspector pane component", () => {
    const props: SessionInspectorPaneProps = { sessionId: "sess-1" };
    expect(props.sessionId).toBe("sess-1");
    expect(typeof SessionInspectorPane).toBe("function");
  });

  it("extracts inspector:send-prompt text only for the matching session", () => {
    expect(
      extractInspectorPromptForSession(
        {
          type: "inspector:send-prompt",
          sessionId: "sess-1",
          text: "Commit changes",
          clusterId: "local",
          sourceId: "insp-1",
        },
        "sess-1",
      ),
    ).toBe("Commit changes");

    expect(
      extractInspectorPromptForSession(
        {
          type: "inspector:send-prompt",
          sessionId: "sess-2",
          text: "Commit changes",
          clusterId: "local",
          sourceId: "insp-1",
        },
        "sess-1",
      ),
    ).toBeUndefined();

    expect(
      extractInspectorPromptForSession(
        {
          type: "window:close",
          kind: "inspector",
          sourceId: "insp-1",
        },
        "sess-1",
      ),
    ).toBeUndefined();
  });
});
