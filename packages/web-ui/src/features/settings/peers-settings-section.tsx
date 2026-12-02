// SPDX-License-Identifier: AGPL-3.0-or-later

import type { PeerNode } from "@soramux/proto-ts";
import { useClusterInfo, useListPeers } from "../../api/cluster";
import {
  LOCAL_CLUSTER_ID,
  normalizeClusterId,
  useActiveClusterId,
} from "../../api/cluster-selection";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import { NativeSelect } from "../../components/ui/form";
import { StatusDot } from "../../components/ui/status-dot";
import { switchClusterAcrossWindows } from "../../platform/use-window-lifecycle";

function peerLabel(peer: PeerNode): string {
  return peer.ref?.displayName || peer.ref?.clusterId || peer.endpointUrl || "Unnamed peer";
}

function PeerRow({
  peer,
  active,
  onSelect,
}: {
  readonly peer: PeerNode;
  readonly active: boolean;
  readonly onSelect: () => void;
}) {
  const clusterId = normalizeClusterId(peer.ref?.clusterId);
  return (
    <li className="rounded-lg border border-border bg-card p-3.5">
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <StatusDot
            tone={peer.online ? "running" : "failed"}
            label={peer.online ? "Online" : "Offline"}
          />
          <span className="truncate text-sm font-medium text-foreground">{peerLabel(peer)}</span>
          {active ? <Badge variant="secondary">Active</Badge> : null}
        </div>
        <Button
          variant={active ? "ghost" : "secondary"}
          size="sm"
          disabled={active || !peer.online}
          onClick={onSelect}
        >
          {active ? "Selected" : "Switch"}
        </Button>
      </div>
      <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[10px] text-muted-foreground">
        <dt>Cluster</dt>
        <dd className="truncate font-mono text-foreground/80">{clusterId}</dd>
        <dt>Endpoint</dt>
        <dd className="truncate font-mono text-foreground/80">{peer.endpointUrl || "—"}</dd>
        <dt>RTT</dt>
        <dd className="text-foreground/80">{peer.online ? `${peer.rttMs} ms` : "unreachable"}</dd>
      </dl>
    </li>
  );
}

export function PeersSettingsSection() {
  const peers = useListPeers();
  const activeCluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const remotePeers = peers.data?.peers ?? [];
  const activePeerVisible = remotePeers.some(
    (peer) => normalizeClusterId(peer.ref?.clusterId) === activeClusterId,
  );

  const selectCluster = (clusterId: string) => {
    switchClusterAcrossWindows(clusterId);
  };

  return (
    <section className="space-y-4">
      <header className="flex flex-wrap items-center justify-between gap-3 border-b border-border pb-4">
        <div>
          <h2 className="text-base font-semibold text-foreground">Federated Peers</h2>
          <p className="mt-1 text-xs text-muted-foreground">
            Switch the active cluster across all open workspace windows.
          </p>
        </div>
        <NativeSelect
          aria-label="Active cluster"
          className="w-auto"
          value={activeClusterId}
          onChange={(event) => selectCluster(event.target.value)}
        >
          <option value={LOCAL_CLUSTER_ID}>local</option>
          {!activePeerVisible && activeClusterId !== LOCAL_CLUSTER_ID ? (
            <option value={activeClusterId}>
              {activeCluster.data?.self?.displayName || activeClusterId}
            </option>
          ) : null}
          {remotePeers.map((peer) => {
            const clusterId = normalizeClusterId(peer.ref?.clusterId);
            return (
              <option key={clusterId} value={clusterId} disabled={!peer.online}>
                {peerLabel(peer)}
                {peer.online ? "" : " (offline)"}
              </option>
            );
          })}
        </NativeSelect>
      </header>

      {peers.isPending ? <p className="text-xs text-muted-foreground">Loading peers…</p> : null}
      {peers.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(peers.error)}</p>
      ) : null}
      {!peers.isPending && !peers.isError && remotePeers.length === 0 ? (
        <EmptyState
          title="No federated peers"
          description="Pair another soramux daemon to switch clusters from here."
        />
      ) : null}

      {remotePeers.length > 0 ? (
        <ul className="space-y-2">
          {remotePeers.map((peer) => {
            const clusterId = normalizeClusterId(peer.ref?.clusterId);
            return (
              <PeerRow
                key={`${clusterId}-${peer.endpointUrl}`}
                peer={peer}
                active={clusterId === activeClusterId}
                onSelect={() => selectCluster(clusterId)}
              />
            );
          })}
        </ul>
      ) : null}

      {activeClusterId !== LOCAL_CLUSTER_ID ? (
        <Button variant="ghost" size="sm" onClick={() => selectCluster(LOCAL_CLUSTER_ID)}>
          Return to local cluster
        </Button>
      ) : null}
    </section>
  );
}
