// SPDX-License-Identifier: AGPL-3.0-or-later

import type { WorktreeInfo } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import { useAnalyzeWorktrees, useProjects } from "../../api/workspace";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import { NativeSelect } from "../../components/ui/form";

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
    <li className="rounded-md border border-border bg-surface-raised px-3 py-2 text-[10px]">
      <div className="flex items-center justify-between gap-2">
        <span className="truncate font-mono text-xs text-text-primary">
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

interface WorktreesSettingsSectionProps {
  readonly projectId: string;
  readonly onProjectChange: (projectId: string) => void;
}

export function WorktreesSettingsSection({
  projectId,
  onProjectChange,
}: WorktreesSettingsSectionProps) {
  const projects = useProjects();
  const analyze = useAnalyzeWorktrees();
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
    <section className="space-y-4">
      <header className="border-b border-border pb-3">
        <h2 className="text-sm font-semibold text-text-primary">Worktree Analysis</h2>
        <p className="mt-0.5 text-xs text-text-muted">
          Inspect disk footprint, dirty state, and orphaned `.worktree/` directories per project.
        </p>
      </header>

      <div className="flex gap-2">
        <NativeSelect
          aria-label="Project"
          value={projectId}
          onChange={(event) => onProjectChange(event.target.value)}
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

      {projects.isError ? (
        <p className="text-xs text-status-failed">{describeConnectError(projects.error)}</p>
      ) : null}
      {analyze.error ? (
        <p className="text-xs text-status-failed">{describeConnectError(analyze.error)}</p>
      ) : null}

      {analysis ? (
        <div className="space-y-3">
          <div className="flex gap-3 text-xs text-text-muted">
            <span>{formatBytes(analysis.totalDiskBytes)} total</span>
            <span>· {analysis.orphanedCount} orphaned</span>
            <span>· {analysis.worktrees.length} worktree(s)</span>
          </div>
          {analysis.worktrees.length === 0 ? (
            <EmptyState
              title="No worktrees found"
              description="Worktrees created under .worktree/ will appear here."
            />
          ) : (
            <ul className="space-y-2">
              {analysis.worktrees.map((worktree) => (
                <WorktreeRow key={worktree.path} worktree={worktree} />
              ))}
            </ul>
          )}
        </div>
      ) : null}
    </section>
  );
}
