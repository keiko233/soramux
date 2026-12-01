// SPDX-License-Identifier: AGPL-3.0-or-later

import { useState } from "react";
import { AgentProvider, type WorktreeInfo } from "@soramux/proto-ts";
import { useClusterInfo } from "../../api/cluster";
import { describeConnectError } from "../../api/errors";
import { useAnalyzeWorktrees, useProjects } from "../../api/workspace";
import { Badge } from "../../components/ui/Badge";
import { Button } from "../../components/ui/Button";
import { Drawer } from "../../components/ui/Drawer";
import { EmptyState } from "../../components/ui/EmptyState";
import { NativeSelect } from "../../components/ui/Form";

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
