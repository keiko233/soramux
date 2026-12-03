// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionInspectorPane } from "../../../../features/inspector/session-inspector-pane";

/**
 * Right-hand column of the session view. Hosts the embedded Inspector window
 * (`(inspector)` route group in a same-origin iframe, ADR 0007 pane
 * presentation), so its tabs keep their own router/query lifecycle.
 */
export function SessionInspectorSlot({ sessionId }: { readonly sessionId: string }) {
  return (
    <div className="hidden w-[400px] shrink-0 bg-side lg:flex">
      <SessionInspectorPane sessionId={sessionId} />
    </div>
  );
}
