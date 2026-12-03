// SPDX-License-Identifier: AGPL-3.0-or-later

import { ConnectError } from "@connectrpc/connect";
import { m } from "../paraglide/messages.js";

export function describeConnectError(error: unknown): string {
  const connectError = ConnectError.from(error);
  return connectError.rawMessage || connectError.message || m.error_request_failed();
}
