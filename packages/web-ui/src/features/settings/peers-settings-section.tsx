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
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "../../components/ui/card";
import { EmptyState } from "../../components/ui/empty-state";
import { NativeSelect } from "../../components/ui/form";
import { StatusDot } from "../../components/ui/status-dot";
import { m } from "../../paraglide/messages.js";
import { switchClusterAcrossWindows } from "../../platform/use-window-lifecycle";

function peerLabel(peer: PeerNode): string {
  return (
    peer.ref?.displayName || peer.ref?.clusterId || peer.endpointUrl || m.settings_peer_unnamed()
  );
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
    <li className="px-5 py-4">
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-2">
          <StatusDot
            tone={peer.online ? "running" : "failed"}
            label={peer.online ? m.settings_peer_online() : m.settings_peer_offline()}
          />
          <span className="truncate text-sm font-medium text-foreground">{peerLabel(peer)}</span>
          {active ? <Badge variant="secondary">{m.common_active()}</Badge> : null}
        </div>
        <Button
          variant={active ? "ghost" : "secondary"}
          size="sm"
          disabled={active || !peer.online}
          onClick={onSelect}
        >
          {active ? m.common_selected() : m.common_switch()}
        </Button>
      </div>
      <dl className="mt-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[11px] text-muted-foreground">
        <dt>{m.settings_peer_cluster()}</dt>
        <dd className="truncate font-mono text-foreground/80">{clusterId}</dd>
        <dt>{m.settings_peer_endpoint()}</dt>
        <dd className="truncate font-mono text-foreground/80">{peer.endpointUrl || "—"}</dd>
        <dt>{m.settings_peer_rtt()}</dt>
        <dd className="text-foreground/80">
          {peer.online ? `${peer.rttMs} ms` : m.settings_peer_unreachable()}
        </dd>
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
      <header className="flex flex-wrap items-center justify-between gap-3">
        <span className="text-xs text-muted-foreground">{m.settings_peer_switch_note()}</span>
        <NativeSelect
          aria-label={m.settings_peer_active_cluster_aria()}
          className="w-auto"
          value={activeClusterId}
          onChange={(event) => selectCluster(event.target.value)}
        >
          <option value={LOCAL_CLUSTER_ID}>{m.settings_cluster_badge_local()}</option>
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
                {peer.online ? "" : m.settings_peer_offline_option()}
              </option>
            );
          })}
        </NativeSelect>
      </header>

      {peers.isPending ? (
        <p className="text-xs text-muted-foreground">{m.settings_peer_loading()}</p>
      ) : null}
      {peers.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(peers.error)}</p>
      ) : null}
      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <CardTitle className="text-sm">{m.settings_peer_federated_title()}</CardTitle>
          <CardDescription>{m.settings_peer_federated_description()}</CardDescription>
        </CardHeader>
        <CardContent className="px-0 py-0">
          {!peers.isPending && !peers.isError && remotePeers.length === 0 ? (
            <EmptyState
              className="m-5"
              title={m.settings_peer_empty_title()}
              description={m.settings_peer_empty_description()}
            />
          ) : null}
          {remotePeers.length > 0 ? (
            <ul className="divide-y divide-border">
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
        </CardContent>
      </Card>

      {activeClusterId !== LOCAL_CLUSTER_ID ? (
        <Button variant="ghost" size="sm" onClick={() => selectCluster(LOCAL_CLUSTER_ID)}>
          {m.settings_peer_return_local()}
        </Button>
      ) : null}
    </section>
  );
}
