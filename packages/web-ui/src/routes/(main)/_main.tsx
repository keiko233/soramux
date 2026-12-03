// SPDX-License-Identifier: AGPL-3.0-or-later

import { Outlet, createFileRoute } from "@tanstack/react-router";
import { useLocale } from "../../platform/locale";
import { WindowHostProvider } from "../../platform/window-host-provider";
import { useWindowLifecycle } from "../../platform/use-window-lifecycle";

export const Route = createFileRoute("/(main)/_main")({
  component: MainWindowLayout,
});

function MainWindowLayout() {
  useWindowLifecycle();
  const locale = useLocale();
  return (
    <WindowHostProvider currentWindow="main">
      <Outlet key={locale} />
    </WindowHostProvider>
  );
}
