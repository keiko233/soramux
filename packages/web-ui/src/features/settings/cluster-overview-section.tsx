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
      <header className="flex items-center justify-between gap-2 border-b border-border pb-3">
        <div>
          <h2 className="text-sm font-semibold text-text-primary">Cluster Overview</h2>
          <p className="mt-0.5 text-xs text-text-muted">
            Daemon status, active cluster identity, and runtime availability.
          </p>
        </div>
        <Badge tone={activeClusterId === "local" ? "neutral" : "accent"}>{activeClusterId}</Badge>
      </header>

      {cluster.isPending ? <p className="text-xs text-text-muted">Loading cluster…</p> : null}
      {cluster.isError ? (
        <p className="text-xs text-status-failed">{describeConnectError(cluster.error)}</p>
      ) : null}

      {info ? (
        <div className="grid gap-3 sm:grid-cols-2">
          <div className="rounded-md border border-border bg-surface-raised p-3">
            <p className="text-[10px] uppercase tracking-wide text-text-muted">Cluster</p>
            <p className="mt-1 truncate text-xs font-medium text-text-primary">
              {info.self?.displayName || info.self?.clusterId || "local"}
            </p>
          </div>
          <div className="rounded-md border border-border bg-surface-raised p-3">
            <p className="text-[10px] uppercase tracking-wide text-text-muted">Daemon Version</p>
            <p className="mt-1 truncate font-mono text-xs text-text-primary">
              {info.daemonVersion || "unknown"}
            </p>
          </div>
          <div className="rounded-md border border-border bg-surface-raised p-3">
            <p className="text-[10px] uppercase tracking-wide text-text-muted">Platform</p>
            <p className="mt-1 font-mono text-xs text-text-primary">
              {info.self?.os || "?"}/{info.self?.arch || "?"}
            </p>
          </div>
          <div className="rounded-md border border-border bg-surface-raised p-3">
            <p className="text-[10px] uppercase tracking-wide text-text-muted">Event Cursor</p>
            <p className="mt-1 font-mono text-xs text-text-primary">
              {info.latestEventSeq.toString()}
            </p>
          </div>
          <div className="rounded-md border border-border bg-surface-raised p-3 sm:col-span-2">
            <p className="text-[10px] uppercase tracking-wide text-text-muted">
              Active Sessions &amp; Runtimes
            </p>
            <p className="mt-1 text-xs text-text-primary">
              {info.activeSessions} active session(s) · {info.availableRuntimes.length} runtime(s)
            </p>
          </div>
        </div>
      ) : null}
    </section>
  );
}
