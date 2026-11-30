import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createRouter } from "@tanstack/react-router";
import { TransportProvider } from "@connectrpc/connect-query";
import { routeTree } from "./routeTree.gen";
import { queryClient } from "./api/query-client";
import { transport } from "./api/transport";
import { EventStreamManager } from "./api/event-stream";
import "./styles.css";

const router = createRouter({ routeTree });

const eventStream = new EventStreamManager(transport);
// Scaffold behaviour: coarse invalidation. Phase 2 patches the affected
// connect-query caches per event type instead. ACP transcript chunks are
// high-frequency and are appended by the transcript view, never refetched.
eventStream.subscribe((event) => {
  if (event.payload.case === "acpUpdate") {
    return;
  }
  void queryClient.invalidateQueries();
});
eventStream.onResync(() => {
  void queryClient.invalidateQueries();
});
eventStream.start();

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("Root element #root not found");
}

createRoot(rootElement).render(
  <StrictMode>
    <TransportProvider transport={transport}>
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </TransportProvider>
  </StrictMode>,
);
