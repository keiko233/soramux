// SPDX-License-Identifier: AGPL-3.0-or-later

import type { WorktreeInfo } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import { useAnalyzeWorktrees, useProjects } from "../../api/workspace";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";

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
    <li className="rounded-lg border border-border bg-card px-3.5 py-2.5 text-[10px]">
      <div className="flex items-center justify-between gap-2">
        <span className="truncate font-mono text-xs text-foreground">
          {worktree.slug || worktree.path}
        </span>
        <div className="flex shrink-0 items-center gap-1">
          {worktree.locked ? <Badge variant="warning">Locked</Badge> : null}
          {worktree.isDirty ? (
            <Badge variant="destructive">Dirty</Badge>
          ) : (
            <Badge variant="muted">Clean</Badge>
          )}
          {worktree.boundSessionId.length === 0 ? <Badge variant="info">Orphan</Badge> : null}
        </div>
      </div>
      <p className="mt-1 text-muted-foreground">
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
      <header className="border-b border-border pb-4">
        <h2 className="text-base font-semibold text-foreground">Worktree Analysis</h2>
        <p className="mt-1 text-xs text-muted-foreground">
          Inspect disk footprint, dirty state, and orphaned `.worktree/` directories per project.
        </p>
      </header>

      <div className="flex gap-2">
        <Select value={projectId} onValueChange={onProjectChange}>
          <SelectTrigger aria-label="Project" className="h-8">
            <SelectValue placeholder="Select a project…" />
          </SelectTrigger>
          <SelectContent>
            {(projects.data?.projects ?? []).map((project) => (
              <SelectItem key={project.projectId} value={project.projectId}>
                {project.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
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
        <p className="text-xs text-destructive">{describeConnectError(projects.error)}</p>
      ) : null}
      {analyze.error ? (
        <p className="text-xs text-destructive">{describeConnectError(analyze.error)}</p>
      ) : null}

      {analysis ? (
        <div className="space-y-3">
          <div className="flex gap-3 text-xs text-muted-foreground">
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
