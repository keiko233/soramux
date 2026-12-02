// SPDX-License-Identifier: AGPL-3.0-or-later

import { type ReactNode } from "react";
import { useClusterInfo } from "../../api/cluster";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../api/cluster-selection";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "../../components/ui/card";
import { Switch } from "../../components/ui/switch";

export function ClusterOverviewSection() {
  const cluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const info = cluster.data;

  return (
    <section className="space-y-4">
      {cluster.isPending ? <p className="text-xs text-muted-foreground">Loading cluster…</p> : null}
      {cluster.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(cluster.error)}</p>
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div>
              <CardTitle className="text-sm">Cluster identity</CardTitle>
              <CardDescription className="mt-1">
                Current daemon and the cluster other windows follow.
              </CardDescription>
            </div>
            <Badge variant={activeClusterId === LOCAL_CLUSTER_ID ? "muted" : "secondary"}>
              {activeClusterId === LOCAL_CLUSTER_ID ? "Local" : "Remote"}
            </Badge>
          </div>
        </CardHeader>
        <CardContent className="grid gap-x-6 gap-y-3 px-5 py-4 text-xs sm:grid-cols-2">
          <Detail
            label="Cluster"
            value={info?.self?.displayName || info?.self?.clusterId || "local"}
          />
          <Detail label="Daemon" value={info?.daemonVersion || "unknown"} mono />
          <Detail
            label="Platform"
            value={`${info?.self?.os || "?"}/${info?.self?.arch || "?"}`}
            mono
          />
          <Detail label="Event cursor" value={info?.latestEventSeq.toString() ?? "?"} mono />
          <Detail label="Active sessions" value={String(info?.activeSessions ?? "?")} />
          <Detail label="Runtimes" value={String(info?.availableRuntimes.length ?? "?")} />
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <CardTitle className="text-sm">Daemon &amp; runtime</CardTitle>
          <CardDescription>Defaults applied to new sessions on this cluster.</CardDescription>
        </CardHeader>
        <CardContent className="divide-y divide-border px-5 py-0">
          <SettingRow
            title="Event stream"
            description="Keep WatchEvents connected while Settings is open."
          >
            <Switch checked disabled aria-label="Event stream enabled" />
          </SettingRow>
          <SettingRow
            title="Run agents in isolated runtimes"
            description="Podman/Docker runtimes come from each session's runtime selection."
          >
            <Switch
              checked={info !== undefined}
              disabled
              aria-label="Isolated runtimes available"
            />
          </SettingRow>
        </CardContent>
      </Card>
    </section>
  );
}

function Detail({
  label,
  value,
  mono = false,
}: {
  readonly label: string;
  readonly value: string;
  readonly mono?: boolean;
}) {
  return (
    <div className="min-w-0">
      <p className="text-[11px] text-muted-foreground">{label}</p>
      <p
        className={["mt-0.5 truncate text-foreground", mono ? "font-mono text-[11px]" : ""].join(
          " ",
        )}
      >
        {value}
      </p>
    </div>
  );
}

export function SettingRow({
  title,
  description,
  children,
}: {
  readonly title: string;
  readonly description: string;
  readonly children: ReactNode;
}) {
  return (
    <div className="flex items-center gap-4 py-3">
      <div className="min-w-0 flex-1 space-y-0.5">
        <p className="text-[13px] font-medium text-foreground">{title}</p>
        <p className="text-xs text-muted-foreground">{description}</p>
      </div>
      {children}
    </div>
  );
}
