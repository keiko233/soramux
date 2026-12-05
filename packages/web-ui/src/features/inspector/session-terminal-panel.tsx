// SPDX-License-Identifier: AGPL-3.0-or-later

import { PtyKind } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import { useSession } from "../../api/sessions";
import { EmptyState } from "../../components/ui/empty-state";
import { m } from "../../paraglide/messages.js";
import { PtyTerminalPanel } from "../terminal/pty-terminal-panel";

/**
 * Loads the session and renders its operator-shell PTY. Hosted both by the
 * standalone `(inspector)` terminal route and by the in-window Dockview
 * `terminal` panel.
 */
export function SessionTerminalPanel({ sessionId }: { readonly sessionId: string }) {
  const session = useSession(sessionId);

  if (session.isPending) {
    return (
      <div className="flex h-full min-h-0 w-full flex-1 items-center justify-center bg-side p-6 text-xs text-tx3">
        {m.inspector_loading_terminal()}
      </div>
    );
  }
  if (session.isError || session.data === undefined) {
    return (
      <div className="flex h-full min-h-0 w-full flex-1 items-center justify-center bg-side p-5">
        <EmptyState
          title={m.inspector_terminal_unavailable()}
          description={
            session.error === null || session.error === undefined
              ? m.inspector_terminal_unavailable_description()
              : describeConnectError(session.error)
          }
        />
      </div>
    );
  }

  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden bg-side">
      <PtyTerminalPanel session={session.data} ptyKind={PtyKind.TERMINAL} />
    </div>
  );
}
