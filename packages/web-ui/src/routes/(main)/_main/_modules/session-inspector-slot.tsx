// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionInspectorPane } from "../../../../features/inspector/session-inspector-pane";

/**
 * Right-hand column of the session view. Hosts the embedded Inspector window
 * (`(inspector)` route group in a same-origin iframe, ADR 0007 pane
 * presentation), so its tabs keep their own router/query lifecycle.
 *
 * The slot stays mounted while the panel is toggled closed (hidden via CSS) and
 * the pane retargets the same iframe when the session changes, so the inspector
 * boots once instead of on every open or session switch.
 */
export function SessionInspectorSlot({
  sessionId,
  open,
}: {
  readonly sessionId: string;
  readonly open: boolean;
}) {
  return (
    <div className={open ? "hidden w-[400px] shrink-0 bg-side lg:flex" : "hidden"}>
      <SessionInspectorPane sessionId={sessionId} />
    </div>
  );
}
