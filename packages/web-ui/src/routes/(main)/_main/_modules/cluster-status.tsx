// SPDX-License-Identifier: AGPL-3.0-or-later

import { Boxes } from "lucide-react";
import { useClusterInfo } from "../../../../api/cluster";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../../../api/cluster-selection";
import { Badge } from "../../../../components/ui/badge";
import { StatusDot } from "../../../../components/ui/status-dot";

export function ClusterStatus() {
  const cluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const isRemote = activeClusterId !== LOCAL_CLUSTER_ID;
  const remoteBadge = isRemote ? (
    <Badge tone="accent" className="gap-1">
      <Boxes className="size-2.5" aria-hidden="true" />
      {activeClusterId}
    </Badge>
  ) : null;
  if (cluster.isPending) {
    return (
      <span className="flex items-center gap-1.5 text-[10px] text-text-muted">
        <StatusDot tone="idle" label="Connecting to daemon" />
        Connecting…
        {remoteBadge}
      </span>
    );
  }
  if (cluster.isError) {
    return (
      <span className="flex items-center gap-1.5 text-[10px] text-status-failed">
        <StatusDot tone="failed" label="Daemon offline" />
        Daemon offline
        {remoteBadge}
      </span>
    );
  }
  return (
    <span className="flex items-center gap-1.5 text-[10px] text-text-secondary">
      <StatusDot tone="running" label="Daemon connected" />
      {cluster.data?.self?.displayName || "Local cluster"}
      {cluster.data?.daemonVersion ? (
        <span className="text-text-muted">v{cluster.data.daemonVersion}</span>
      ) : null}
      {remoteBadge}
    </span>
  );
}
