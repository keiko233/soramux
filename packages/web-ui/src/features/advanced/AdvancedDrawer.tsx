// SPDX-License-Identifier: AGPL-3.0-or-later

import { useState } from "react";
import { AgentProvider, type PeerNode, type WorktreeInfo } from "@soramux/proto-ts";
import { useClusterInfo, useListPeers } from "../../api/cluster";
import {
  LOCAL_CLUSTER_ID,
  normalizeClusterId,
  switchActiveCluster,
  useActiveClusterId,
} from "../../api/cluster-selection";
import { describeConnectError } from "../../api/errors";
import { queryClient } from "../../api/query-client";
import { useAnalyzeWorktrees, useProjects } from "../../api/workspace";
import { Badge } from "../../components/ui/Badge";
import { Button } from "../../components/ui/Button";
import { Drawer } from "../../components/ui/Drawer";
import { EmptyState } from "../../components/ui/EmptyState";
import { NativeSelect } from "../../components/ui/Form";
import { StatusDot } from "../../components/ui/StatusDot";

const PROVIDER_LABEL: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "Unknown",
  [AgentProvider.CLAUDE_CODE]: "Claude Code",
  [AgentProvider.CODEX]: "Codex",
  [AgentProvider.ANTIGRAVITY]: "Antigravity",
  [AgentProvider.OPENCODE]: "OpenCode",
  [AgentProvider.CURSOR]: "Cursor",
  [AgentProvider.CUSTOM]: "Custom",
};

const INSTALL_HINT: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "",
  [AgentProvider.CLAUDE_CODE]: "Install `claude-agent-acp` and Claude Code.",
  [AgentProvider.CODEX]: "Install `codex-acp` and the Codex CLI.",
  [AgentProvider.ANTIGRAVITY]: "Install the Antigravity CLI (`agy acp`).",
  [AgentProvider.OPENCODE]: "Install OpenCode; its ACP entrypoint is `opencode acp`.",
  [AgentProvider.CURSOR]: "Install the Cursor ACP adapter.",
  [AgentProvider.CUSTOM]: "Set a custom command for this provider.",
};

function formatBytes(bytes: bigint): string {
  const numeric = Number(bytes);
  if (numeric >= 1024 ** 3) {
    return `${(numeric / 1024 ** 3).toFixed(1)} GiB`;
  }
  if (numeric >= 1024 ** 2) {
    return `${(numeric / 1024 ** 2).toFixed(1)} MiB`;
  }
  if (numeric >= 1024) {
    return `${(numeric / 1024).toFixed(1)} KiB`;
  }
  return `${numeric} B`;
}

function WorktreeRow({ worktree }: { readonly worktree: WorktreeInfo }) {
  return (
    <li className="rounded-md border border-border px-2 py-1.5 text-[10px]">
      <div className="flex items-center justify-between gap-2">
        <span className="truncate font-mono text-text-primary">
          {worktree.slug || worktree.path}
        </span>
        <div className="flex shrink-0 items-center gap-1">
          {worktree.locked ? <Badge tone="warning">Locked</Badge> : null}
          {worktree.isDirty ? (
            <Badge tone="danger">Dirty</Badge>
          ) : (
            <Badge tone="neutral">Clean</Badge>
          )}
          {worktree.boundSessionId.length === 0 ? <Badge tone="info">Orphan</Badge> : null}
        </div>
      </div>
      <p className="mt-1 text-text-muted">
        {worktree.branch || "detached"} · {formatBytes(worktree.diskBytes)} ·{" "}
        {worktree.unmergedCommits} unmerged
      </p>
    </li>
  );
}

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
    <li className="rounded-md border border-border p-2">
      <div className="flex items-center justify-between gap-2">
        <div className="flex min-w-0 items-center gap-1.5">
          <StatusDot
            tone={peer.online ? "running" : "failed"}
            label={peer.online ? "Online" : "Offline"}
          />
          <span className="truncate text-xs text-text-primary">{peerLabel(peer)}</span>
          {active ? <Badge tone="accent">Active</Badge> : null}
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
      <dl className="mt-1.5 grid grid-cols-[auto_1fr] gap-x-2 gap-y-0.5 text-[10px] text-text-muted">
        <dt>Cluster</dt>
        <dd className="truncate font-mono text-text-secondary">{clusterId}</dd>
        <dt>Endpoint</dt>
        <dd className="truncate font-mono text-text-secondary">{peer.endpointUrl || "—"}</dd>
        <dt>RTT</dt>
        <dd className="text-text-secondary">{peer.online ? `${peer.rttMs} ms` : "unreachable"}</dd>
      </dl>
    </li>
  );
}

function FederatedPeersSection() {
  const peers = useListPeers();
  const activeCluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const remotePeers = peers.data?.peers ?? [];
  const activePeerVisible = remotePeers.some(
    (peer) => normalizeClusterId(peer.ref?.clusterId) === activeClusterId,
  );

  const selectCluster = (clusterId: string) => {
    switchActiveCluster(queryClient, clusterId);
  };

  return (
    <section className="space-y-2">
      <div className="flex items-center justify-between gap-2">
        <h3 className="text-xs font-semibold uppercase tracking-wide text-text-secondary">
          Federated Peers
        </h3>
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
      </div>
      {peers.isPending ? <p className="text-xs text-text-muted">Loading peers…</p> : null}
      {peers.isError ? (
        <p className="text-xs text-status-failed">{describeConnectError(peers.error)}</p>
      ) : null}
      {!peers.isPending && !peers.isError && remotePeers.length === 0 ? (
        <EmptyState
          title="No federated peers"
          description="Pair another soramux daemon to switch clusters from here."
        />
      ) : null}
      {remotePeers.length > 0 ? (
        <ul className="space-y-1.5">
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

export function AdvancedDrawer({
  open,
  onOpenChange,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const cluster = useClusterInfo();
  const projects = useProjects();
  const analyze = useAnalyzeWorktrees();
  const [projectId, setProjectId] = useState("");

  const info = cluster.data;
  const analysis = analyze.data;

  const runAnalysis = async () => {
    if (projectId.length === 0) {
      return;
    }
    try {
      await analyze.mutateAsync({ projectId });
    } catch {
      // The mutation error is rendered below.
    }
  };

  return (
    <Drawer
      open={open}
      onOpenChange={onOpenChange}
      title="Advanced"
      description="Cluster diagnostics, agent detection, and worktree analysis."
    >
      <div className="space-y-6">
        <FederatedPeersSection />

        <section className="space-y-2">
          <h3 className="text-xs font-semibold uppercase tracking-wide text-text-secondary">
            Cluster Info
          </h3>
          {cluster.isPending ? <p className="text-xs text-text-muted">Loading cluster…</p> : null}
          {cluster.isError ? (
            <p className="text-xs text-status-failed">{describeConnectError(cluster.error)}</p>
          ) : null}
          {info ? (
            <div className="grid grid-cols-2 gap-2 text-[10px]">
              <div className="rounded-md border border-border p-2">
                <p className="text-text-muted">Cluster</p>
                <p className="truncate text-text-primary">
                  {info.self?.displayName || info.self?.clusterId || "local"}
                </p>
              </div>
              <div className="rounded-md border border-border p-2">
                <p className="text-text-muted">Daemon</p>
                <p className="truncate text-text-primary">{info.daemonVersion || "unknown"}</p>
              </div>
              <div className="rounded-md border border-border p-2">
                <p className="text-text-muted">Platform</p>
                <p className="text-text-primary">
                  {info.self?.os || "?"}/{info.self?.arch || "?"}
                </p>
              </div>
              <div className="rounded-md border border-border p-2">
                <p className="text-text-muted">Event cursor</p>
                <p className="text-text-primary">{info.latestEventSeq.toString()}</p>
              </div>
              <div className="col-span-2 rounded-md border border-border p-2">
                <p className="text-text-muted">Active sessions · runtimes</p>
                <p className="text-text-primary">
                  {info.activeSessions} · {info.availableRuntimes.length} runtime(s)
                </p>
              </div>
            </div>
          ) : null}
        </section>

        <section className="space-y-2">
          <h3 className="text-xs font-semibold uppercase tracking-wide text-text-secondary">
            Detected Agents
          </h3>
          {(info?.detectedAgents.length ?? 0) === 0 ? (
            <EmptyState title="No agents detected" description="Provider probes run at startup." />
          ) : null}
          <ul className="space-y-1.5">
            {info?.detectedAgents.map((agent) => (
              <li key={agent.provider} className="rounded-md border border-border p-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs text-text-primary">
                    {PROVIDER_LABEL[agent.provider]}
                  </span>
                  <div className="flex gap-1">
                    <Badge tone={agent.acpAvailable ? "running" : "neutral"}>
                      ACP {agent.acpAvailable ? "available" : "missing"}
                    </Badge>
                    <Badge tone={agent.ptyAvailable ? "info" : "neutral"}>
                      PTY {agent.ptyAvailable ? "available" : "missing"}
                    </Badge>
                  </div>
                </div>
                <p className="mt-1 text-[10px] text-text-muted">
                  {agent.acpCommand || agent.version || "No entrypoint resolved"}
                </p>
                {!agent.acpAvailable ? (
                  <p className="mt-1 text-[10px] text-status-waiting-ask">
                    ACP adapter missing. {INSTALL_HINT[agent.provider]}
                  </p>
                ) : null}
              </li>
            ))}
          </ul>
        </section>

        <section className="space-y-2">
          <h3 className="text-xs font-semibold uppercase tracking-wide text-text-secondary">
            Worktree Analysis
          </h3>
          <div className="flex gap-2">
            <NativeSelect
              aria-label="Project"
              value={projectId}
              onChange={(event) => setProjectId(event.target.value)}
            >
              <option value="">Select a project…</option>
              {(projects.data?.projects ?? []).map((project) => (
                <option key={project.projectId} value={project.projectId}>
                  {project.name}
                </option>
              ))}
            </NativeSelect>
            <Button
              variant="secondary"
              size="sm"
              disabled={projectId.length === 0 || analyze.isPending}
              onClick={() => void runAnalysis()}
            >
              {analyze.isPending ? "Analyzing…" : "Analyze"}
            </Button>
          </div>
          {analyze.error ? (
            <p className="text-[10px] text-status-failed">{describeConnectError(analyze.error)}</p>
          ) : null}
          {analysis ? (
            <div className="space-y-2">
              <div className="flex gap-2 text-[10px] text-text-muted">
                <span>{formatBytes(analysis.totalDiskBytes)} total</span>
                <span>· {analysis.orphanedCount} orphaned</span>
                <span>· {analysis.worktrees.length} worktrees</span>
              </div>
              <ul className="space-y-1.5">
                {analysis.worktrees.map((worktree) => (
                  <WorktreeRow key={worktree.path} worktree={worktree} />
                ))}
              </ul>
            </div>
          ) : null}
        </section>
      </div>
    </Drawer>
  );
}
