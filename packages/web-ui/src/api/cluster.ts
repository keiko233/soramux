// SPDX-License-Identifier: AGPL-3.0-or-later

import { createQueryOptions, skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { ClusterService, type AgentProvider } from "@soramux/proto-ts";
import { recordAdapterInstallEvent } from "./adapter-installs";
import { getActiveClusterId, LOCAL_CLUSTER_ID } from "./cluster-selection";
import { queryClient } from "./query-client";
import { getClusterTransport, useClusterTransport } from "./transport";

export function clusterInfoQueryOptions(clusterId = getActiveClusterId()) {
  return createQueryOptions(
    ClusterService.method.getClusterInfo,
    {},
    { transport: getClusterTransport(clusterId) },
  );
}

export function listPeersQueryOptions(clusterId = getActiveClusterId()) {
  return createQueryOptions(
    ClusterService.method.listPeers,
    {},
    { transport: getClusterTransport(clusterId) },
  );
}

export function useClusterInfo(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(ClusterService.method.getClusterInfo, {}, { transport });
}

export function useListPeers(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(ClusterService.method.listPeers, {}, { transport });
}

/**
 * Always queries the local daemon's peer registry so the machine switcher lists
 * this machine plus all paired peers even while another peer cluster is active.
 */
export function useLocalPeers() {
  return useQuery(
    ClusterService.method.listPeers,
    {},
    { transport: getClusterTransport(LOCAL_CLUSTER_ID) },
  );
}

export function useAgentCapabilities(clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(ClusterService.method.listAgentCapabilities, {}, { transport });
}

/**
 * Profile-scoped capabilities (ADR 0009/0010). An empty `profileId` asks the
 * daemon for its existing default profile without creating one; `providerId`
 * selects exactly one catalog row (`custom:*` rows share `AGENT_PROVIDER_CUSTOM`).
 */
function profileCapabilitiesQueryOptions(
  provider: AgentProvider,
  providerId: string,
  profileId: string,
  clusterId = getActiveClusterId(),
) {
  return createQueryOptions(
    ClusterService.method.getProfileCapabilities,
    { provider, profileId, providerId },
    { transport: getClusterTransport(clusterId) },
  );
}

export function useProfileCapabilities(
  provider: AgentProvider,
  providerId: string,
  profileId: string,
  clusterId?: string,
) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(
    ClusterService.method.getProfileCapabilities,
    providerId.length === 0 ? skipToken : { provider, profileId, providerId },
    { transport },
  );
}

/**
 * Enqueues background probes and returns immediately with `inFlight = true`.
 * Completion is delivered by `DaemonEvent.capabilityUpdated`.
 */
export function useRefreshAgentCapabilities(clusterId?: string) {
  const transport = useClusterTransport();
  const targetTransport = clusterId === undefined ? transport : getClusterTransport(clusterId);
  const targetClusterId = clusterId === undefined ? getActiveClusterId() : clusterId;
  return useMutation(ClusterService.method.refreshAgentCapabilities, {
    transport: targetTransport,
    onSuccess: (response, request) => {
      if (request.provider === undefined) {
        return;
      }
      queryClient.setQueryData(
        profileCapabilitiesQueryOptions(
          request.provider,
          request.providerId ?? "",
          request.profileId ?? "",
          targetClusterId,
        ).queryKey,
        response,
      );
    },
  });
}

/**
 * Starts an async `InstallAgentAdapter` job. Progress is delivered by
 * `DaemonEvent.adapterInstallUpdated` and patched into the install-job cache by
 * `EventStreamManager`; `useAdapterInstallJob` reads the latest status.
 */
export function useInstallAgentAdapter(clusterId?: string) {
  const transport = useClusterTransport();
  const targetTransport = clusterId === undefined ? transport : getClusterTransport(clusterId);
  const targetClusterId = clusterId ?? getActiveClusterId();
  return useMutation(ClusterService.method.installAgentAdapter, {
    transport: targetTransport,
    onSuccess: (response) => {
      if (response.job === undefined) {
        return;
      }
      recordAdapterInstallEvent(response.job, targetClusterId);
    },
  });
}

export function useReloadAgentConfig(clusterId?: string) {
  const transport = useClusterTransport();
  const targetTransport = clusterId === undefined ? transport : getClusterTransport(clusterId);
  return useMutation(ClusterService.method.reloadAgentConfig, { transport: targetTransport });
}

export function useSyncAcpRegistry(clusterId?: string) {
  const transport = useClusterTransport();
  const targetTransport = clusterId === undefined ? transport : getClusterTransport(clusterId);
  return useMutation(ClusterService.method.syncAcpRegistry, { transport: targetTransport });
}

export function useListAcpRegistry(query: string, clusterId?: string) {
  const activeTransport = useClusterTransport();
  const transport = clusterId === undefined ? activeTransport : getClusterTransport(clusterId);
  return useQuery(ClusterService.method.listAcpRegistry, query.length === 0 ? {} : { query }, {
    transport,
  });
}

export function useUpsertCustomAgent(clusterId?: string) {
  const transport = useClusterTransport();
  const targetTransport = clusterId === undefined ? transport : getClusterTransport(clusterId);
  return useMutation(ClusterService.method.upsertCustomAgent, { transport: targetTransport });
}

export function useRemoveCustomAgent(clusterId?: string) {
  const transport = useClusterTransport();
  const targetTransport = clusterId === undefined ? transport : getClusterTransport(clusterId);
  return useMutation(ClusterService.method.removeCustomAgent, { transport: targetTransport });
}
