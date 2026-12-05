// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect } from "react";
import type { QueryClient } from "@tanstack/react-query";
import { Outlet, createRootRouteWithContext } from "@tanstack/react-router";
import { syncDocumentLocale, useLocale } from "../platform/locale";

export interface RouterContext {
  readonly queryClient: QueryClient;
}

export const Route = createRootRouteWithContext<RouterContext>()({
  component: RootLayout,
});

function RootLayout() {
  const locale = useLocale();

  useEffect(() => {
    syncDocumentLocale(locale);
  }, [locale]);

  return (
    <div className="h-full min-h-screen bg-background text-foreground">
      <Outlet />
    </div>
  );
}
