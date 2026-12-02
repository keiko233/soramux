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
      <header className="border-b border-border pb-3">
        <h2 className="text-sm font-semibold text-text-primary">Detected Agents</h2>
        <p className="mt-0.5 text-xs text-text-muted">
          ACP-native entrypoints and PTY fallback binaries discovered by the daemon.
        </p>
      </header>

      {cluster.isPending ? <p className="text-xs text-text-muted">Probing agents…</p> : null}
      {cluster.isError ? (
        <p className="text-xs text-status-failed">{describeConnectError(cluster.error)}</p>
      ) : null}
      {!cluster.isPending && !cluster.isError && agents.length === 0 ? (
        <EmptyState title="No agents detected" description="Provider probes run at startup." />
      ) : null}

      <ul className="space-y-2">
        {agents.map((agent) => (
          <li
            key={agent.provider}
            className="rounded-md border border-border bg-surface-raised p-3"
          >
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-medium text-text-primary">
                {SETTINGS_PROVIDER_LABEL[agent.provider]}
              </span>
              <div className="flex gap-1.5">
                <Badge tone={agent.acpAvailable ? "running" : "neutral"}>
                  ACP {agent.acpAvailable ? "available" : "missing"}
                </Badge>
                <Badge tone={agent.ptyAvailable ? "info" : "neutral"}>
                  PTY {agent.ptyAvailable ? "available" : "missing"}
                </Badge>
              </div>
            </div>
            <p className="mt-1.5 font-mono text-[10px] text-text-muted">
              {agent.acpCommand || agent.version || "No entrypoint resolved"}
            </p>
            {!agent.acpAvailable ? (
              <p className="mt-1.5 text-[10px] text-status-waiting-ask">
                ACP adapter missing. {SETTINGS_INSTALL_HINT[agent.provider]}
              </p>
            ) : null}
          </li>
        ))}
      </ul>
    </section>
  );
}
