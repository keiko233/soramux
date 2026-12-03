// SPDX-License-Identifier: AGPL-3.0-or-later

import { createFileRoute } from "@tanstack/react-router";
import { clusterInfoQueryOptions } from "../../api/cluster";
import { useLocale } from "../../platform/locale";
import { useWindowLifecycle } from "../../platform/use-window-lifecycle";
import { SettingsWindowShell } from "./settings/_modules/settings-window-shell";

export const Route = createFileRoute("/(settings)/settings")({
  loader: async ({ context }) => {
    await context.queryClient.ensureQueryData(clusterInfoQueryOptions()).catch(() => undefined);
  },
  component: SettingsWindowRoute,
});

function SettingsWindowRoute() {
  useWindowLifecycle();
  const locale = useLocale();
  return <SettingsWindowShell key={locale} />;
}
