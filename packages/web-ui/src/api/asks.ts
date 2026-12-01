// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMutation, useQuery } from "@connectrpc/connect-query";
import { CoordinationService } from "@soramux/proto-ts";

export function usePendingAsks() {
  return useQuery(CoordinationService.method.listPendingAsks, {});
}

export function useResolveAsk() {
  return useMutation(CoordinationService.method.resolveAsk);
}
