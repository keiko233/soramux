// SPDX-License-Identifier: AGPL-3.0-or-later

import { Gauge, Settings2 } from "lucide-react";
import { useAccounts, useQuotaSnapshots } from "../../../../api/accounts";
import { useClusterInfo, useListPeers } from "../../../../api/cluster";
import { Button } from "../../../../components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import { useWindowHost } from "../../../../platform/window-host-provider";
import { cn } from "../../../../components/ui/cn";
import { Popover, PopoverContent, PopoverTrigger } from "../../../../components/ui/popover";

function fiveHourUsagePercent(
  windows: readonly { readonly windowName: string; readonly usedPercent: number }[],
): number | undefined {
  const fiveHour = windows.find((window) => window.windowName.toLowerCase().includes("5h"));
  const value = fiveHour ?? windows[0];
  return value === undefined ? undefined : Math.min(100, Math.max(0, value.usedPercent));
}

function activeAccountId(
  accounts: readonly { readonly profileId: string; readonly authReady: boolean }[],
): string | undefined {
  return (accounts.find((account) => account.authReady) ?? accounts[0])?.profileId;
}

export function SidebarUtilityBar({
  onOpenQuota,
  className,
}: {
  readonly onOpenQuota: () => void;
  readonly className?: string;
}) {
  const { openWindow } = useWindowHost();
  const accounts = useAccounts();
  const snapshots = useQuotaSnapshots([]);
  const cluster = useClusterInfo();
  const peers = useListPeers();

  const accountId = activeAccountId(accounts.data?.accounts ?? []);
  const snapshot =
    snapshots.data?.snapshots.find((entry) => entry.profileId === accountId) ??
    snapshots.data?.snapshots[0];
  const usage = snapshot === undefined ? undefined : fiveHourUsagePercent(snapshot.windows);
  const onlinePeers = peers.data?.peers.filter((peer) => peer.online).length;
  const machine = cluster.data?.self?.displayName || cluster.data?.self?.clusterId || "cluster";
  const peerRows = peers.data?.peers ?? [];

  return (
    <div className={cn("flex items-center gap-0.5", className)}>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Settings"
            onClick={() => openWindow({ kind: "settings", path: "/settings" })}
            className="text-muted-foreground hover:text-foreground"
          >
            <Settings2 />
          </Button>
        </TooltipTrigger>
        <TooltipContent>Settings</TooltipContent>
      </Tooltip>

      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="sm"
            aria-label={
              usage === undefined
                ? "Usage and quota"
                : `Usage and quota: ${usage.toFixed(0)}% of 5-hour window used`
            }
            onClick={onOpenQuota}
            className="h-8 gap-1.5 px-2 text-xs font-normal text-muted-foreground hover:text-foreground"
          >
            <Gauge />
            <span>{usage === undefined ? "Quota" : `${usage.toFixed(0)}%`}</span>
          </Button>
        </TooltipTrigger>
        <TooltipContent>Usage &amp; quota</TooltipContent>
      </Tooltip>

      <Popover>
        <Tooltip>
          <TooltipTrigger asChild>
            <PopoverTrigger asChild>
              <button
                type="button"
                className="flex h-8 items-center gap-2 rounded-md px-2 text-xs text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                aria-label={
                  onlinePeers === undefined
                    ? `${machine} cluster status`
                    : `${machine}, ${onlinePeers} peers online`
                }
              >
                <span
                  className={cn(
                    "size-1.5 rounded-full",
                    cluster.isError || peers.isError ? "bg-destructive" : "bg-success",
                  )}
                  aria-hidden="true"
                />
                <span className="max-w-36 truncate">
                  {machine}
                  {onlinePeers === undefined
                    ? ""
                    : ` · ${onlinePeers} peer${onlinePeers === 1 ? "" : "s"}`}
                </span>
              </button>
            </PopoverTrigger>
          </TooltipTrigger>
          <TooltipContent>{cluster.isError ? "Daemon offline" : "Cluster status"}</TooltipContent>
        </Tooltip>
        <PopoverContent align="start" side="top" className="w-72 p-3">
          <p className="text-[11px] font-medium tracking-wide text-muted-foreground">Cluster</p>
          <p className="mt-1 truncate text-sm font-medium">{machine}</p>
          {cluster.data?.self?.clusterId ? (
            <p className="mt-0.5 truncate font-mono text-[10px] text-muted-foreground">
              {cluster.data.self.clusterId}
            </p>
          ) : null}
          <div className="mt-3 space-y-1.5">
            {peerRows.length === 0 ? (
              <p className="text-xs text-muted-foreground">No federated peers.</p>
            ) : (
              peerRows.map((peer) => (
                <div
                  key={`${peer.ref?.clusterId ?? peer.endpointUrl}-${peer.endpointUrl}`}
                  className="flex items-center gap-2 text-xs"
                >
                  <span
                    className={cn(
                      "size-1.5 shrink-0 rounded-full",
                      peer.online ? "bg-success" : "bg-status-idle",
                    )}
                    aria-hidden="true"
                  />
                  <span className="min-w-0 flex-1 truncate">
                    {peer.ref?.displayName || peer.ref?.clusterId || peer.endpointUrl}
                  </span>
                  <span className="text-muted-foreground">
                    {peer.online ? `${peer.rttMs} ms` : "offline"}
                  </span>
                </div>
              ))
            )}
          </div>
        </PopoverContent>
      </Popover>
    </div>
  );
}
