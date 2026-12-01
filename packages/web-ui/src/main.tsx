import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, createRouter } from "@tanstack/react-router";
import { TransportProvider } from "@connectrpc/connect-query";
import { routeTree } from "./routeTree.gen";
import { queryClient } from "./api/query-client";
import { getClusterTransport } from "./api/transport";
import { EventStreamManager } from "./api/event-stream";
import "./styles.css";

const router = createRouter({ routeTree });

const eventStream = new EventStreamManager(getClusterTransport, queryClient);
eventStream.start();

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("Root element #root not found");
}

createRoot(rootElement).render(
  <StrictMode>
    <TransportProvider transport={getClusterTransport("local")}>
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </TransportProvider>
  </StrictMode>,
);
