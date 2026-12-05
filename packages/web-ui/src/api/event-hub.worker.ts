// SPDX-License-Identifier: AGPL-3.0-or-later

/// <reference lib="webworker" />

import { EventHubBroker, type EventHubPortLike } from "./event-hub-core";
import { getEventHubTransport } from "./transport";

const scope = self as unknown as SharedWorkerGlobalScope;

const broker = new EventHubBroker({
  transportForCluster: getEventHubTransport,
});

scope.onconnect = (event: MessageEvent) => {
  const port = event.ports[0];
  if (port === undefined) {
    return;
  }
  const data: unknown = event.data;
  const windowId =
    typeof data === "object" &&
    data !== null &&
    "windowId" in data &&
    typeof data.windowId === "string" &&
    data.windowId.length > 0
      ? data.windowId
      : `port-${Math.random().toString(36).slice(2)}`;
  broker.attach(port as unknown as EventHubPortLike, windowId);
  port.start();
};
