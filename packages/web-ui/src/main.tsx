// SPDX-License-Identifier: AGPL-3.0-or-later

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createRouter } from "@tanstack/react-router";
import { TransportProvider } from "@connectrpc/connect-query";
import { routeTree } from "./route-tree.gen";
import { queryClient } from "./api/query-client";
import { readBearerToken, useClusterTransport } from "./api/transport";
import { m } from "./paraglide/messages.js";
import { syncDocumentLocale } from "./platform/locale";
import "./styles.css";

// Persist any `#token=…` fragment from the initial `--web` launch URL before
// client-side route transitions or child window iframes alter `location.hash`.
readBearerToken();
syncDocumentLocale();

const router = createRouter({
  routeTree,
  context: { queryClient },
});

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}

function ClusterTransportRouter() {
  const transport = useClusterTransport();
  return (
    <TransportProvider transport={transport}>
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </TransportProvider>
  );
}

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error(m.error_root_element_missing());
}

createRoot(rootElement).render(
  <StrictMode>
    <ClusterTransportRouter />
  </StrictMode>,
);
