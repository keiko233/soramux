// SPDX-License-Identifier: AGPL-3.0-or-later

import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { WorkspaceService } from "@soramux/proto-ts";
import { clusterTransportKey, getActiveClusterId } from "./cluster-selection";
import { queryClient } from "./query-client";
import { useClusterTransport } from "./transport";

const PREVIEW_METHODS = new Set(["ListPreviewEndpoints"]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

/**
 * Invalidates cached `WorkspaceService.ListPreviewEndpoints` queries for `sessionId`
 * on the target cluster when tunnels open, close, or emit `PreviewEndpointUpdated`.
 */
export function invalidatePreviewEndpoints(
  sessionId: string,
  clusterId = getActiveClusterId(),
): Promise<void> {
  const transportKey = clusterTransportKey(clusterId);
  return queryClient.invalidateQueries({
    predicate: (query) => {
      const meta = query.queryKey[1];
      if (!isRecord(meta)) {
        return false;
      }
      if (
        meta.transport !== transportKey ||
        meta.serviceName !== "soramux.v1.WorkspaceService" ||
        typeof meta.methodName !== "string" ||
        !PREVIEW_METHODS.has(meta.methodName)
      ) {
        return false;
      }
      return isRecord(meta.input) && meta.input.sessionId === sessionId;
    },
  });
}

export function usePreviewEndpoints(sessionId: string | undefined, enabled = true) {
  const transport = useClusterTransport();
  return useQuery(
    WorkspaceService.method.listPreviewEndpoints,
    !enabled || sessionId === undefined || sessionId.length === 0 ? skipToken : { sessionId },
    { transport },
  );
}

export function useOpenPreviewTunnel() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.openPreviewTunnel, {
    transport,
    onSuccess: (endpoint) => {
      if (endpoint.sessionId.length > 0) {
        void invalidatePreviewEndpoints(endpoint.sessionId);
      }
    },
  });
}

export function useClosePreviewTunnel() {
  const transport = useClusterTransport();
  return useMutation(WorkspaceService.method.closePreviewTunnel, {
    transport,
    onSuccess: (_response, variables) => {
      if (typeof variables.sessionId === "string" && variables.sessionId.length > 0) {
        void invalidatePreviewEndpoints(variables.sessionId);
      }
    },
  });
}
