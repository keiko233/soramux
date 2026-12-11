// SPDX-License-Identifier: AGPL-3.0-or-later

import type { DaemonEvent } from "@soramux/proto-ts";

/**
 * Returns the session a daemon event concerns, or `undefined` when the event
 * is cluster-global (accounts, catalogs, layout presets). Filtering happens
 * before React churn, so events for other sessions never patch this window.
 */
export function eventSessionId(event: DaemonEvent): string | undefined {
  switch (event.payload.case) {
    case "sessionUpserted":
      return event.payload.value.sessionId;
    case "sessionRemovedId":
      return event.payload.value;
    case "askCreated":
      return event.payload.value.sessionId;
    case "acpUpdate":
      return event.payload.value.sessionId;
    case "turnEnded":
      return event.payload.value.sessionId;
    case "messagePosted":
      return event.payload.value.toSessionId;
    case "taskReported":
      return event.payload.value.sessionId;
    case "delegatedTaskUpdated":
      return event.payload.value.parentSessionId;
    case "checkpointCreated":
    case "promptQueueUpdated":
    case "previewEndpointUpdated":
    case "projectActionUpdated":
    case "quotaFailoverTriggered":
      return event.payload.value.sessionId;
    default:
      return undefined;
  }
}
