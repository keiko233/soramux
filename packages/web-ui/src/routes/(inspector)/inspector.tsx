// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { useWindowLifecycle } from "../../platform/use-window-lifecycle";
import { InspectorWindowShell } from "./inspector/_modules/inspector-window-shell";

export const Route = createFileRoute("/(inspector)/inspector")({
  component: InspectorWindowRoute,
});

function InspectorWindowRoute() {
  useWindowLifecycle();
  return <InspectorWindowShell />;
}
