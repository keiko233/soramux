// SPDX-License-Identifier: AGPL-3.0-or-later

import { ConnectError } from "@connectrpc/connect";

export function describeConnectError(error: unknown): string {
  const connectError = ConnectError.from(error);
  return connectError.rawMessage || connectError.message || "Request failed";
}
