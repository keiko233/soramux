// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMutation, useQuery } from "@connectrpc/connect-query";
import { CoordinationService } from "@soramux/proto-ts";
import { useClusterTransport } from "./transport";

export function usePendingAsks() {
  const transport = useClusterTransport();
  return useQuery(CoordinationService.method.listPendingAsks, {}, { transport });
}

export function useResolveAsk() {
  const transport = useClusterTransport();
  return useMutation(CoordinationService.method.resolveAsk, { transport });
}
