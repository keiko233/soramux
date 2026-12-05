// SPDX-License-Identifier: AGPL-3.0-or-later

import type { DaemonEvent, WorkspaceInvalidationKind } from "@soramux/proto-ts";
import type { ComponentType } from "react";
import GitPullRequest from "~icons/solar/git-pull-request-linear";
import PieChart from "~icons/solar/pie-chart-2-linear";
import TerminalIcon from "~icons/solar/code-square-linear";
import Folder from "~icons/solar/folder-2-linear";
import { m } from "../../paraglide/messages.js";
import type { InspectorTab } from "../../platform/window-spec";

export interface InspectorTabDefinition {
  readonly id: InspectorTab;
  readonly label: string;
  readonly icon: ComponentType<{ readonly className?: string }>;
  readonly to: `/inspector/$sessionId/${InspectorTab}`;
}

/**
 * Ordered inspector tab registry. To extend the inspector with a new tab:
 * 1. Add the tab id to `InspectorTab` in `platform/window-spec.ts`.
 * 2. Create `routes/(inspector)/inspector/$sessionId/<tab>.tsx`.
 * 3. Add one entry here.
 */
export const INSPECTOR_TABS: readonly InspectorTabDefinition[] = [
  {
    id: "changes",
    get label() {
      return m.inspector_tab_changes();
    },
    icon: GitPullRequest,
    to: "/inspector/$sessionId/changes",
  },
  {
    id: "context",
    get label() {
      return m.inspector_tab_context();
    },
    icon: PieChart,
    to: "/inspector/$sessionId/context",
  },
  {
    id: "terminal",
    get label() {
      return m.inspector_tab_terminal();
    },
    icon: TerminalIcon,
    to: "/inspector/$sessionId/terminal",
  },
  {
    id: "files",
    get label() {
      return m.inspector_tab_files();
    },
    icon: Folder,
    to: "/inspector/$sessionId/files",
  },
];

export function findInspectorTab(id: string): InspectorTabDefinition | undefined {
  return INSPECTOR_TABS.find((tab) => tab.id === id);
}

export function inspectorTabBadge(
  tabId: InspectorTab,
  changedFileCount: number,
): number | undefined {
  if (tabId === "changes" && changedFileCount > 0) {
    return changedFileCount;
  }
  return undefined;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isCompletedToolAcpUpdate(rawJson: string): boolean {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawJson);
  } catch {
    return false;
  }
  if (!isRecord(parsed)) {
    return false;
  }
  if (parsed.sessionUpdate !== "tool_call" && parsed.sessionUpdate !== "tool_call_update") {
    return false;
  }
  return parsed.status === "completed";
}

/**
 * Returns true when a daemon event indicates the inspected session's working
 * tree or git state may have changed and should be refreshed.
 */
export function shouldRefreshInspectorForEvent(event: DaemonEvent, sessionId: string): boolean {
  if (sessionId.length === 0) {
    return false;
  }
  switch (event.payload.case) {
    case "turnEnded":
      return event.payload.value.sessionId === sessionId;
    case "sessionUpserted":
      return event.payload.value.sessionId === sessionId;
    case "acpUpdate":
      return (
        event.payload.value.sessionId === sessionId &&
        isCompletedToolAcpUpdate(event.payload.value.updateJson)
      );
    case "workspaceInvalidated":
      return event.payload.value.sessionId === sessionId;
    default:
      return false;
  }
}

/**
 * Returns the authoritative invalidation kinds for the matching session.
 * Empty/unspecified kinds mean "all workspace queries".
 */
export function workspaceInvalidationForEvent(
  event: DaemonEvent,
  sessionId: string,
): readonly WorkspaceInvalidationKind[] | undefined {
  if (event.payload.case !== "workspaceInvalidated") {
    return undefined;
  }
  if (sessionId.length === 0 || event.payload.value.sessionId !== sessionId) {
    return undefined;
  }
  return [...event.payload.value.kinds];
}
