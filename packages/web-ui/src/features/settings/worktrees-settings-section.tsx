// SPDX-License-Identifier: AGPL-3.0-or-later

import type { WorktreeInfo } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import { useAnalyzeWorktrees, useProjects } from "../../api/workspace";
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
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { m } from "../../paraglide/messages.js";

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
    <li className="px-5 py-3 text-[10px]">
      <div className="flex items-center justify-between gap-2">
        <span className="truncate font-mono text-xs text-foreground">
          {worktree.slug || worktree.path}
        </span>
        <div className="flex shrink-0 items-center gap-1">
          {worktree.locked ? <Badge variant="warning">{m.settings_worktree_locked()}</Badge> : null}
          {worktree.isDirty ? (
            <Badge variant="destructive">{m.settings_worktree_dirty()}</Badge>
          ) : (
            <Badge variant="muted">{m.settings_worktree_clean()}</Badge>
          )}
          {worktree.boundSessionId.length === 0 ? (
            <Badge variant="info">{m.settings_worktree_orphan()}</Badge>
          ) : null}
        </div>
      </div>
      <p className="mt-1 text-muted-foreground">
        {worktree.branch || m.settings_worktree_detached()} · {formatBytes(worktree.diskBytes)} ·{" "}
        {worktree.unmergedCommits === 1
          ? m.settings_worktree_unmerged_one({ count: worktree.unmergedCommits })
          : m.settings_worktree_unmerged_other({ count: worktree.unmergedCommits })}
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
      <div className="flex flex-wrap gap-2">
        <Select value={projectId} onValueChange={onProjectChange}>
          <SelectTrigger aria-label={m.settings_worktree_project_aria()} className="h-8">
            <SelectValue placeholder={m.settings_worktree_select_project()} />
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
          {analyze.isPending ? m.common_analyzing() : m.common_analyze()}
        </Button>
      </div>

      {projects.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(projects.error)}</p>
      ) : null}
      {analyze.error ? (
        <p className="text-xs text-destructive">{describeConnectError(analyze.error)}</p>
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div>
              <CardTitle className="text-sm">{m.settings_worktree_analysis_title()}</CardTitle>
              <CardDescription>{m.settings_worktree_analysis_description()}</CardDescription>
            </div>
            {analysis ? (
              <div className="flex flex-wrap gap-2 text-[11px] text-muted-foreground">
                <span>
                  {m.settings_worktree_total({ size: formatBytes(analysis.totalDiskBytes) })}
                </span>
                <span>
                  · {m.settings_worktree_orphaned_count({ count: analysis.orphanedCount })}
                </span>
                <span>
                  ·{" "}
                  {analysis.worktrees.length === 1
                    ? m.settings_worktree_count_one({ count: analysis.worktrees.length })
                    : m.settings_worktree_count_other({ count: analysis.worktrees.length })}
                </span>
              </div>
            ) : null}
          </div>
        </CardHeader>
        <CardContent className="px-0 py-0">
          {analysis ? (
            analysis.worktrees.length === 0 ? (
              <EmptyState
                className="m-5"
                title={m.settings_worktree_empty_title()}
                description={m.settings_worktree_empty_description()}
              />
            ) : (
              <ul className="divide-y divide-border">
                {analysis.worktrees.map((worktree) => (
                  <WorktreeRow key={worktree.path} worktree={worktree} />
                ))}
              </ul>
            )
          ) : (
            <p className="px-5 py-6 text-xs text-muted-foreground">
              {m.settings_worktree_choose_hint()}
            </p>
          )}
        </CardContent>
      </Card>
    </section>
  );
}
