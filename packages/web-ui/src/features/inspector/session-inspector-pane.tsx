// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useState } from "react";
import X from "~icons/solar/close-linear";
import { describeConnectError } from "../../api/errors";
import { useSendPrompt } from "../../api/sessions";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import type { WindowBusMessage } from "../../platform/window-bus";
import { WindowPane } from "../../platform/window-pane";
import type { InspectorTab } from "../../platform/window-spec";

export interface SessionInspectorPaneProps {
  readonly sessionId: string;
  readonly initialTab?: InspectorTab;
  readonly className?: string;
  /**
   * Optional override for handling `inspector:send-prompt` messages posted by
   * the embedded inspector (for example Commit or Create PR). When omitted,
   * the pane dispatches `SessionService.SendPrompt` directly.
   */
  readonly onSendPrompt?: (text: string) => void;
}

export function extractInspectorPromptForSession(
  message: WindowBusMessage,
  sessionId: string,
): string | undefined {
  if (message.type !== "inspector:send-prompt" || message.sessionId !== sessionId) {
    return undefined;
  }
  return message.text;
}

/**
 * Embedded session inspector pane hosted as an independent window route group
 * (`/inspector/$sessionId/$tab`) via `WindowPane` (ADR 0007).
 *
 * @public
 */
export function SessionInspectorPane({
  sessionId,
  initialTab,
  className,
  onSendPrompt,
}: SessionInspectorPaneProps) {
  const sendPrompt = useSendPrompt();
  const [promptError, setPromptError] = useState<string | undefined>(undefined);

  const handleMessage = useCallback(
    (message: WindowBusMessage) => {
      const promptText = extractInspectorPromptForSession(message, sessionId);
      if (promptText === undefined) {
        return;
      }
      setPromptError(undefined);
      if (onSendPrompt !== undefined) {
        onSendPrompt(promptText);
        return;
      }
      sendPrompt.mutate(
        { sessionId, text: promptText },
        {
          onError: (error) => {
            setPromptError(describeConnectError(error));
          },
        },
      );
    },
    [onSendPrompt, sendPrompt, sessionId],
  );

  return (
    <aside
      aria-label={m.inspector_open_session_aria()}
      className={cn(
        "flex h-full min-h-0 w-full flex-col border-l border-border bg-sidebar",
        className,
      )}
    >
      {promptError !== undefined ? (
        <div
          role="alert"
          className="flex items-start gap-2 border-b border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive"
        >
          <span className="min-w-0 flex-1">{promptError}</span>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={m.common_dismiss_error()}
            onClick={() => setPromptError(undefined)}
            className="size-5 shrink-0 text-destructive hover:text-destructive"
          >
            <X className="size-4" />
          </Button>
        </div>
      ) : null}
      <WindowPane
        kind="inspector"
        sessionId={sessionId}
        {...(initialTab === undefined ? {} : { initialTab })}
        onMessage={handleMessage}
        className="min-h-0 flex-1"
      />
    </aside>
  );
}
