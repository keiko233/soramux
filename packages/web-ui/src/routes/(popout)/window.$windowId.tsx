// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { PopoutWindowShell } from "./window/_modules/popout-window-shell";

export const Route = createFileRoute("/(popout)/window/$windowId")({
  component: PopoutWindowRoute,
});

function PopoutWindowRoute() {
  const { windowId } = Route.useParams();
  return <PopoutWindowShell windowId={windowId} />;
}
