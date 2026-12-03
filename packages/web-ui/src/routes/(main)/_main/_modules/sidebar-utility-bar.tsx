// SPDX-License-Identifier: AGPL-3.0-or-later

import type { QuotaWindow } from "@soramux/proto-ts";
import AltArrowUp from "~icons/solar/alt-arrow-up-linear";
import Settings2 from "~icons/solar/settings-linear";
import { useAccounts, useQuotaSnapshots } from "../../../../api/accounts";
import { useClusterInfo, useListPeers } from "../../../../api/cluster";
import { cn } from "../../../../components/ui/cn";
import { Kbd } from "../../../../components/ui/kbd";
import { Popover, PopoverContent, PopoverTrigger } from "../../../../components/ui/popover";
import { m } from "../../../../paraglide/messages.js";
import { useWindowHost } from "../../../../platform/window-host-provider";

type QuotaTone = "neutral" | "warn" | "err";

const QUOTA_BAR_CLASS: Record<QuotaTone, string> = {
  neutral: "bg-ac",
  warn: "bg-warning",
  err: "bg-err",
};

const QUOTA_TEXT_CLASS: Record<QuotaTone, string> = {
  neutral: "text-foreground",
  warn: "text-warning",
  err: "text-err",
};

function quotaTone(usedPercent: number): QuotaTone {
  if (usedPercent >= 95) {
    return "err";
  }
  if (usedPercent >= 75) {
    return "warn";
  }
  return "neutral";
}

function fiveHourWindow(windows: readonly QuotaWindow[]): QuotaWindow | undefined {
  return windows.find((window) => window.windowName.toLowerCase().includes("5h")) ?? windows[0];
}

function activeAccountId(
  accounts: readonly { readonly profileId: string; readonly authReady: boolean }[],
): string | undefined {
  return (accounts.find((account) => account.authReady) ?? accounts[0])?.profileId;
}

export function SidebarUtilityBar({
  onOpenQuota,
  showQuota = true,
  className,
}: {
  readonly onOpenQuota: () => void;
  readonly showQuota?: boolean;
  readonly className?: string;
}) {
  const { openWindow } = useWindowHost();
  const accounts = useAccounts();
  const snapshots = useQuotaSnapshots([]);
  const cluster = useClusterInfo();
  const peers = useListPeers();

  const accountList = accounts.data?.accounts ?? [];
  const accountId = activeAccountId(accountList);
  const account = accountList.find((entry) => entry.profileId === accountId);
  const snapshot =
    snapshots.data?.snapshots.find((entry) => entry.profileId === accountId) ??
    snapshots.data?.snapshots[0];
  const quotaWindow = snapshot === undefined ? undefined : fiveHourWindow(snapshot.windows);
  const usage =
    quotaWindow === undefined ? undefined : Math.min(100, Math.max(0, quotaWindow.usedPercent));
  const tone = usage === undefined ? "neutral" : quotaTone(usage);

  const onlinePeers = peers.data?.peers.filter((peer) => peer.online).length;
  const machine =
    cluster.data?.self?.displayName || cluster.data?.self?.clusterId || m.sidebar_cluster();
  const peerRows = peers.data?.peers ?? [];
  const hasRemotePeers = peerRows.length > 0;
  const peerSummary =
    onlinePeers === undefined
      ? undefined
      : onlinePeers === 0
        ? m.sidebar_no_peers_online()
        : onlinePeers === 1
          ? m.sidebar_peer_online_one({ count: onlinePeers })
          : m.sidebar_peer_online_other({ count: onlinePeers });

  const peerRow = (
    <>
      <span
        className={cn(
          "size-1.5 shrink-0",
          cluster.isError || peers.isError ? "bg-err" : "bg-success",
        )}
        aria-hidden="true"
      />
      <span className="min-w-0 flex-1 truncate text-[13px] text-tx">{machine}</span>
      {cluster.isError ? (
        <span className="shrink-0 text-xs text-err">{m.sidebar_daemon_offline()}</span>
      ) : peerSummary !== undefined ? (
        <span className="shrink-0 text-xs text-tx3">{peerSummary}</span>
      ) : null}
      {hasRemotePeers ? (
        <AltArrowUp className="size-3.5 shrink-0 text-tx3" aria-hidden="true" />
      ) : null}
    </>
  );

  return (
    <div className={cn("flex flex-col gap-0.5 border-t border-background p-2", className)}>
      {hasRemotePeers ? (
        <Popover>
          <PopoverTrigger asChild>
            <button
              type="button"
              className="flex min-h-8 w-full items-center gap-2 px-2 text-left text-tx2 transition-colors hover:bg-s2 hover:text-tx"
              aria-label={
                onlinePeers === undefined
                  ? m.sidebar_cluster_aria({ machine })
                  : m.sidebar_peers_online_aria({ machine, count: onlinePeers })
              }
            >
              {peerRow}
            </button>
          </PopoverTrigger>
          <PopoverContent align="start" side="top" className="w-72">
            <div className="flex flex-col gap-0.5">
              <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
                {m.sidebar_cluster()}
              </span>
              <span className="truncate text-sm font-medium text-tx">{machine}</span>
              {cluster.data?.self?.clusterId ? (
                <span className="truncate font-mono text-[10px] text-tx3">
                  {cluster.data.self.clusterId}
                </span>
              ) : null}
            </div>
            <div className="flex flex-col gap-1.5">
              {peerRows.map((peer) => (
                <div
                  key={`${peer.ref?.clusterId ?? peer.endpointUrl}-${peer.endpointUrl}`}
                  className="flex items-center gap-2 text-xs"
                >
                  <span
                    className={cn(
                      "size-1.5 shrink-0",
                      peer.online ? "bg-success" : "bg-status-idle",
                    )}
                    aria-hidden="true"
                  />
                  <span className="min-w-0 flex-1 truncate text-tx2">
                    {peer.ref?.displayName || peer.ref?.clusterId || peer.endpointUrl}
                  </span>
                  <span className="shrink-0 tabular-nums text-tx3">
                    {peer.online ? `${peer.rttMs} ms` : m.common_offline()}
                  </span>
                </div>
              ))}
            </div>
          </PopoverContent>
        </Popover>
      ) : (
        <div
          className="flex min-h-8 w-full items-center gap-2 px-2"
          aria-label={
            onlinePeers === undefined
              ? m.sidebar_cluster_aria({ machine })
              : m.sidebar_peers_online_aria({ machine, count: onlinePeers })
          }
        >
          {peerRow}
        </div>
      )}

      {showQuota ? (
        <button
          type="button"
          onClick={onOpenQuota}
          aria-label={
            usage === undefined
              ? m.sidebar_quota_aria_unknown()
              : m.sidebar_quota_aria_percent({ percent: usage.toFixed(0) })
          }
          className="flex w-full flex-col gap-1.5 px-2.5 py-2 text-left transition-colors hover:bg-s2"
        >
          <span className="flex w-full items-center justify-between gap-3 text-xs">
            <span className="min-w-0 flex-1 truncate text-tx2">
              {account === undefined
                ? m.sidebar_quota()
                : snapshot !== undefined && quotaWindow !== undefined
                  ? `${account.name} · ${m.quota_window_5h()}`
                  : account.name}
            </span>
            <span
              className={cn(
                "shrink-0 tabular-nums",
                usage === undefined ? "text-tx3" : QUOTA_TEXT_CLASS[tone],
              )}
            >
              {usage === undefined ? "—" : `${usage.toFixed(0)}%`}
            </span>
          </span>
          <span className="h-1 w-full overflow-hidden bg-s3" aria-hidden="true">
            <span
              className={cn("block h-full", QUOTA_BAR_CLASS[tone])}
              style={{ width: `${usage ?? 0}%` }}
            />
          </span>
        </button>
      ) : null}

      <button
        type="button"
        onClick={() => openWindow({ kind: "settings", path: "/settings" })}
        className="flex min-h-8 w-full items-center gap-2 px-2 text-left text-[13px] text-tx2 transition-colors hover:bg-s2 hover:text-tx"
      >
        <Settings2 className="size-4 shrink-0 text-tx3" aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate">{m.sidebar_settings()}</span>
        <Kbd>⌘,</Kbd>
      </button>
    </div>
  );
}
