// SPDX-License-Identifier: AGPL-3.0-or-later

import type { PeerNode } from "@soramux/proto-ts";
import Home from "~icons/solar/home-linear";
import Layers from "~icons/solar/layers-linear";
import { useClusterInfo, useListPeers } from "../../api/cluster";
import {
  LOCAL_CLUSTER_ID,
  normalizeClusterId,
  useActiveClusterId,
} from "../../api/cluster-selection";
import { describeConnectError } from "../../api/errors";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { m } from "../../paraglide/messages.js";
import { switchClusterAcrossWindows } from "../../platform/use-window-lifecycle";
import { RemoteAndMobilePairingCards } from "../mobile/remote-and-mobile-pairing-cards";
import {
  SettingsCard,
  SettingsCardHeader,
  SettingsSectionLabel,
  SettingsTableHead,
  SettingsTableRow,
  StatusPill,
} from "./settings-panel";

function peerLabel(peer: PeerNode): string {
  return (
    peer.ref?.displayName || peer.ref?.clusterId || peer.endpointUrl || m.settings_peer_unnamed()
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
  const activeName =
    activeClusterId === LOCAL_CLUSTER_ID
      ? activeCluster.data?.self?.displayName || m.settings_cluster_badge_local()
      : activeCluster.data?.self?.displayName || activeClusterId;

  const selectCluster = (clusterId: string) => {
    switchClusterAcrossWindows(clusterId);
  };

  return (
    <section className="flex flex-col gap-6">
      <SettingsCard className="flex flex-row flex-wrap items-center gap-4 p-4">
        <div className="flex min-w-[220px] flex-1 flex-col gap-0.5">
          <span className="text-[14px] leading-5 font-semibold text-foreground">
            {m.settings_peer_active_cluster_aria()}
          </span>
          <span className="text-[12px] leading-4 text-tx3">{m.settings_peer_switch_note()}</span>
        </div>
        <div className="flex w-full items-center gap-2 sm:w-auto">
          <span
            className={cnDot(
              activeClusterId === LOCAL_CLUSTER_ID ||
                remotePeers.some(
                  (peer) =>
                    peer.online && normalizeClusterId(peer.ref?.clusterId) === activeClusterId,
                ),
            )}
            aria-hidden="true"
          />
          <Select value={activeClusterId} onValueChange={selectCluster}>
            <SelectTrigger
              aria-label={m.settings_peer_active_cluster_aria()}
              className="h-7 w-[240px]"
            >
              <SelectValue placeholder={activeName} />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={LOCAL_CLUSTER_ID}>
                {activeCluster.data?.self?.displayName || m.settings_cluster_badge_local()}
              </SelectItem>
              {!activePeerVisible && activeClusterId !== LOCAL_CLUSTER_ID ? (
                <SelectItem value={activeClusterId}>{activeName}</SelectItem>
              ) : null}
              {remotePeers.map((peer) => {
                const clusterId = normalizeClusterId(peer.ref?.clusterId);
                return (
                  <SelectItem key={clusterId} value={clusterId} disabled={!peer.online}>
                    {peerLabel(peer)}
                    {peer.online ? "" : m.settings_peer_offline_option()}
                  </SelectItem>
                );
              })}
            </SelectContent>
          </Select>
        </div>
      </SettingsCard>

      {peers.isPending ? <p className="text-xs text-tx3">{m.settings_peer_loading()}</p> : null}
      {peers.isError ? (
        <p className="text-xs text-err">{describeConnectError(peers.error)}</p>
      ) : null}

      <SettingsCard>
        <SettingsCardHeader
          title={m.settings_peer_federated_title()}
          description={m.settings_peer_federated_description()}
        />
        {!peers.isPending && !peers.isError && remotePeers.length === 0 ? (
          <EmptyState
            className="m-4"
            icon={<Layers className="size-5" />}
            title={m.settings_peer_empty_title()}
            description={m.settings_peer_empty_description()}
          />
        ) : null}
        {remotePeers.length > 0 ? (
          <>
            <SettingsTableHead className="grid-cols-[1.2fr_1.8fr_100px_70px_100px]">
              <span>{m.settings_peer_cluster()}</span>
              <span>{m.settings_peer_endpoint()}</span>
              <span>{m.settings_peer_status()}</span>
              <span>{m.settings_peer_rtt()}</span>
              <span />
            </SettingsTableHead>
            {remotePeers.map((peer) => {
              const clusterId = normalizeClusterId(peer.ref?.clusterId);
              const active = clusterId === activeClusterId;
              return (
                <SettingsTableRow
                  key={`${clusterId}-${peer.endpointUrl}`}
                  className="grid-cols-[1.2fr_1.8fr_100px_70px_100px]"
                >
                  <span className="flex min-w-0 items-center gap-2">
                    <span className="truncate font-medium text-foreground">{peerLabel(peer)}</span>
                    {active ? (
                      <span className="inline-flex h-5 shrink-0 items-center bg-ac px-1 text-[11px] leading-none font-medium text-ac-ink">
                        {m.common_active()}
                      </span>
                    ) : null}
                  </span>
                  <span className="truncate font-mono text-xs text-tx2">
                    {peer.endpointUrl || "—"}
                  </span>
                  {peer.online ? (
                    <StatusPill tone="ok">{m.settings_peer_online()}</StatusPill>
                  ) : (
                    <StatusPill tone="idle">{m.settings_peer_offline()}</StatusPill>
                  )}
                  <span
                    className={peer.online ? "text-xs tabular-nums text-tx2" : "text-xs text-tx3"}
                  >
                    {peer.online ? `${peer.rttMs} ms` : m.settings_peer_unreachable()}
                  </span>
                  <Button
                    type="button"
                    size="sm"
                    disabled={active || !peer.online}
                    onClick={() => selectCluster(clusterId)}
                  >
                    {active ? m.common_selected() : m.common_switch()}
                  </Button>
                </SettingsTableRow>
              );
            })}
          </>
        ) : null}
      </SettingsCard>

      <RemoteAndMobilePairingCards />

      {activeClusterId !== LOCAL_CLUSTER_ID ? (
        <div className="flex flex-wrap items-center gap-3">
          <Button type="button" size="sm" onClick={() => selectCluster(LOCAL_CLUSTER_ID)}>
            <Home className="size-3.5" />
            {m.settings_peer_return_local()}
          </Button>
          <SettingsSectionLabel className="normal-case">
            {m.settings_peer_empty_description()}
          </SettingsSectionLabel>
        </div>
      ) : null}
    </section>
  );
}

function cnDot(online: boolean): string {
  return online ? "size-1.5 shrink-0 bg-ok" : "size-1.5 shrink-0 bg-idle";
}
