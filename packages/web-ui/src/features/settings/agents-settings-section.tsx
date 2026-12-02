// SPDX-License-Identifier: AGPL-3.0-or-later

import { useClusterInfo } from "../../api/cluster";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import { EmptyState } from "../../components/ui/empty-state";
import { SETTINGS_INSTALL_HINT, SETTINGS_PROVIDER_LABEL } from "./labels";

export function AgentsSettingsSection() {
  const cluster = useClusterInfo();
  const agents = cluster.data?.detectedAgents ?? [];

  return (
    <section className="space-y-4">
      <header className="border-b border-border pb-4">
        <h2 className="text-base font-semibold text-foreground">Detected Agents</h2>
        <p className="mt-1 text-xs text-muted-foreground">
          ACP-native entrypoints and PTY fallback binaries discovered by the daemon.
        </p>
      </header>

      {cluster.isPending ? <p className="text-xs text-muted-foreground">Probing agents…</p> : null}
      {cluster.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(cluster.error)}</p>
      ) : null}
      {!cluster.isPending && !cluster.isError && agents.length === 0 ? (
        <EmptyState title="No agents detected" description="Provider probes run at startup." />
      ) : null}

      <ul className="space-y-2">
        {agents.map((agent) => (
          <li key={agent.provider} className="rounded-lg border border-border bg-card p-3.5">
            <div className="flex items-center justify-between gap-2">
              <span className="text-sm font-medium text-foreground">
                {SETTINGS_PROVIDER_LABEL[agent.provider]}
              </span>
              <div className="flex gap-1.5">
                <Badge variant={agent.acpAvailable ? "success" : "muted"}>
                  ACP {agent.acpAvailable ? "available" : "missing"}
                </Badge>
                <Badge variant={agent.ptyAvailable ? "secondary" : "muted"}>
                  PTY {agent.ptyAvailable ? "available" : "missing"}
                </Badge>
              </div>
            </div>
            <p className="mt-1.5 font-mono text-[10px] text-muted-foreground">
              {agent.acpCommand || agent.version || "No entrypoint resolved"}
            </p>
            {!agent.acpAvailable ? (
              <p className="mt-1.5 text-[10px] text-warning">
                ACP adapter missing. {SETTINGS_INSTALL_HINT[agent.provider]}
              </p>
            ) : null}
          </li>
        ))}
      </ul>
    </section>
  );
}
