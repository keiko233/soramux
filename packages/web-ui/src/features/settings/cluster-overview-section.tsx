// SPDX-License-Identifier: AGPL-3.0-or-later

import { useClusterInfo } from "../../api/cluster";
import { describeConnectError } from "../../api/errors";
import { useActiveClusterId } from "../../api/cluster-selection";
import { Badge } from "../../components/ui/badge";

export function ClusterOverviewSection() {
  const cluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const info = cluster.data;

  return (
    <section className="space-y-4">
      <header className="flex items-center justify-between gap-2 border-b border-border pb-4">
        <div>
          <h2 className="text-base font-semibold text-foreground">Cluster Overview</h2>
          <p className="mt-1 text-xs text-muted-foreground">
            Daemon status, active cluster identity, and runtime availability.
          </p>
        </div>
        <Badge variant={activeClusterId === "local" ? "muted" : "secondary"}>
          {activeClusterId}
        </Badge>
      </header>

      {cluster.isPending ? <p className="text-xs text-muted-foreground">Loading cluster…</p> : null}
      {cluster.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(cluster.error)}</p>
      ) : null}

      {info ? (
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="rounded-lg border border-border bg-card p-3.5">
            <p className="text-[10px] uppercase tracking-wide text-muted-foreground">Cluster</p>
            <p className="mt-1 truncate text-sm font-medium text-foreground">
              {info.self?.displayName || info.self?.clusterId || "local"}
            </p>
          </div>
          <div className="rounded-lg border border-border bg-card p-3.5">
            <p className="text-[10px] uppercase tracking-wide text-muted-foreground">
              Daemon Version
            </p>
            <p className="mt-1 truncate font-mono text-xs text-foreground">
              {info.daemonVersion || "unknown"}
            </p>
          </div>
          <div className="rounded-lg border border-border bg-card p-3.5">
            <p className="text-[10px] uppercase tracking-wide text-muted-foreground">Platform</p>
            <p className="mt-1 font-mono text-xs text-foreground">
              {info.self?.os || "?"}/{info.self?.arch || "?"}
            </p>
          </div>
          <div className="rounded-lg border border-border bg-card p-3.5">
            <p className="text-[10px] uppercase tracking-wide text-muted-foreground">
              Event Cursor
            </p>
            <p className="mt-1 font-mono text-xs text-foreground">
              {info.latestEventSeq.toString()}
            </p>
          </div>
          <div className="rounded-lg border border-border bg-card p-3.5 sm:col-span-2">
            <p className="text-[10px] uppercase tracking-wide text-muted-foreground">
              Active Sessions &amp; Runtimes
            </p>
            <p className="mt-1 text-xs text-foreground">
              {info.activeSessions} active session(s) · {info.availableRuntimes.length} runtime(s)
            </p>
          </div>
        </div>
      ) : null}
    </section>
  );
}
