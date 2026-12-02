// SPDX-License-Identifier: AGPL-3.0-or-later

import { useClusterInfo } from "../../api/cluster";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "../../components/ui/card";
import { EmptyState } from "../../components/ui/empty-state";
import { SETTINGS_INSTALL_HINT, SETTINGS_PROVIDER_LABEL } from "./labels";

export function AgentsSettingsSection() {
  const cluster = useClusterInfo();
  const agents = cluster.data?.detectedAgents ?? [];

  return (
    <section className="space-y-4">
      {cluster.isPending ? <p className="text-xs text-muted-foreground">Probing agents…</p> : null}
      {cluster.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(cluster.error)}</p>
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <CardTitle className="text-sm">Detected agents</CardTitle>
          <CardDescription>
            ACP-native entrypoints are preferred; PTY is the fallback transport.
          </CardDescription>
        </CardHeader>
        <CardContent className="px-0 py-0">
          {!cluster.isPending && !cluster.isError && agents.length === 0 ? (
            <EmptyState
              className="m-5"
              title="No agents detected"
              description="Provider probes run at daemon startup."
            />
          ) : null}
          <div className="divide-y divide-border">
            {agents.map((agent) => (
              <div key={agent.provider} className="flex items-start gap-3 px-5 py-4">
                <span className="mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-md border border-border bg-muted font-mono text-[10px] uppercase text-muted-foreground">
                  {SETTINGS_PROVIDER_LABEL[agent.provider].slice(0, 2)}
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-sm font-medium text-foreground">
                      {SETTINGS_PROVIDER_LABEL[agent.provider]}
                    </span>
                    <Badge variant={agent.acpAvailable ? "success" : "muted"}>
                      ACP {agent.acpAvailable ? "ready" : "missing"}
                    </Badge>
                    <Badge variant={agent.ptyAvailable ? "secondary" : "muted"}>
                      PTY {agent.ptyAvailable ? "ready" : "missing"}
                    </Badge>
                  </div>
                  <p className="mt-1 truncate font-mono text-[11px] text-muted-foreground">
                    {agent.acpCommand || agent.version || "No entrypoint resolved"}
                  </p>
                  {!agent.acpAvailable ? (
                    <p className="mt-1.5 text-[11px] leading-relaxed text-warning">
                      {SETTINGS_INSTALL_HINT[agent.provider]}
                    </p>
                  ) : null}
                </div>
              </div>
            ))}
          </div>
        </CardContent>
      </Card>
    </section>
  );
}
