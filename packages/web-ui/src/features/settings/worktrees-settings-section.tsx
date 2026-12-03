// SPDX-License-Identifier: AGPL-3.0-or-later

import type { WorktreeInfo } from "@soramux/proto-ts";
import Folder from "~icons/solar/folder-2-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import MenuDots from "~icons/solar/menu-dots-linear";
import ScanLine from "~icons/solar/scanner-linear";
import Trash from "~icons/solar/trash-bin-trash-linear";
import { useState } from "react";
import { describeConnectError } from "../../api/errors";
import { useAnalyzeWorktrees, useProjects, usePruneWorktrees } from "../../api/workspace";
import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "../../components/ui/dropdown-menu";
import { EmptyState } from "../../components/ui/empty-state";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { m } from "../../paraglide/messages.js";
import { SettingsCard, SettingsTableHead, SettingsTableRow } from "./settings-panel";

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

function worktreeName(worktree: WorktreeInfo): string {
  return worktree.slug || worktree.path;
}

function isPrunable(worktree: WorktreeInfo): boolean {
  return worktree.boundSessionId.length === 0 && !worktree.locked && worktree.unmergedCommits === 0;
}

function WorktreeStateTags({ worktree }: { readonly worktree: WorktreeInfo }) {
  return (
    <span className="flex flex-wrap items-center gap-1">
      {worktree.boundSessionId.length === 0 ? (
        <span className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-err">
          {m.settings_worktree_orphan()}
        </span>
      ) : null}
      {worktree.isDirty ? (
        <span className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-warn">
          {m.settings_worktree_dirty()}
        </span>
      ) : (
        <span className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-ok">
          {m.settings_worktree_clean()}
        </span>
      )}
      {worktree.locked ? (
        <span className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-tx2">
          {m.settings_worktree_locked()}
        </span>
      ) : null}
    </span>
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
  const prune = usePruneWorktrees();
  const analysis = analyze.data;
  const [scanned, setScanned] = useState(false);
  const [pruneTarget, setPruneTarget] = useState<WorktreeInfo | undefined>(undefined);
  const [includeDirty, setIncludeDirty] = useState(false);
  const [notice, setNotice] = useState<string | undefined>(undefined);

  const runAnalysis = async () => {
    if (projectId.length === 0) {
      return;
    }
    try {
      await analyze.mutateAsync({ projectId });
      setScanned(true);
    } catch {
      // The mutation error is rendered below.
    }
  };

  const runPrune = async () => {
    if (pruneTarget === undefined || projectId.length === 0) {
      return;
    }
    try {
      const response = await prune.mutateAsync({
        projectId,
        dryRun: false,
        includeDirty,
      });
      setNotice(
        m.settings_worktree_pruned({
          count: response.removedPaths.length,
          size: formatBytes(response.reclaimedBytes),
        }),
      );
      setPruneTarget(undefined);
      setIncludeDirty(false);
      await runAnalysis();
    } catch {
      // The mutation error is rendered in the dialog.
    }
  };

  const dirtyCount = analysis?.worktrees.filter((worktree) => worktree.isDirty).length ?? 0;
  const unmergedCount =
    analysis?.worktrees.filter((worktree) => worktree.unmergedCommits > 0).length ?? 0;

  return (
    <section className="flex flex-col gap-6">
      <SettingsCard className="flex flex-col gap-3 p-4">
        <div className="flex flex-col gap-0.5">
          <span className="text-[14px] leading-5 font-semibold text-foreground">
            {m.settings_worktree_analysis_title()}
          </span>
          <span className="text-[12px] leading-4 text-tx3">
            {m.settings_worktree_analysis_description()}
          </span>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Select value={projectId} onValueChange={onProjectChange}>
            <SelectTrigger
              aria-label={m.settings_worktree_project_aria()}
              className="h-7 w-[280px]"
            >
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
            type="button"
            size="sm"
            variant="primary"
            disabled={projectId.length === 0 || analyze.isPending}
            onClick={() => void runAnalysis()}
          >
            {analyze.isPending ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <ScanLine className="size-3.5" />
            )}
            {analyze.isPending ? m.common_analyzing() : m.common_analyze()}
          </Button>
          <span className="flex-1" />
          {scanned && analysis !== undefined ? (
            <span className="text-[12px] leading-4 text-tx3">
              {m.settings_worktree_scanned_just_now()}
            </span>
          ) : null}
        </div>
      </SettingsCard>

      {projects.isError ? (
        <p className="text-xs text-err">{describeConnectError(projects.error)}</p>
      ) : null}
      {analyze.error ? (
        <p className="text-xs text-err">{describeConnectError(analyze.error)}</p>
      ) : null}
      {notice !== undefined ? (
        <p className="text-[12px] leading-4 text-tx2" role="status">
          {notice}
        </p>
      ) : null}

      {analysis !== undefined ? (
        <>
          <div className="flex flex-wrap items-center gap-4 px-0.5">
            <span className="text-[14px] leading-5 font-semibold tabular-nums text-foreground">
              {analysis.worktrees.length === 1
                ? m.settings_worktree_count_one({ count: analysis.worktrees.length })
                : m.settings_worktree_count_other({ count: analysis.worktrees.length })}
            </span>
            <span className="text-[13px] leading-5 tabular-nums text-tx2">
              {m.settings_worktree_total({ size: formatBytes(analysis.totalDiskBytes) })}
            </span>
            {analysis.orphanedCount > 0 ? (
              <span className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-err">
                {m.settings_worktree_orphaned_count({ count: analysis.orphanedCount })}
              </span>
            ) : null}
            {dirtyCount > 0 ? (
              <span className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-warn">
                {m.settings_worktree_dirty_count({ count: dirtyCount })}
              </span>
            ) : null}
            {unmergedCount > 0 ? (
              <span className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-tx2">
                {m.settings_worktree_unmerged_count({ count: unmergedCount })}
              </span>
            ) : null}
          </div>

          <SettingsCard>
            {analysis.worktrees.length === 0 ? (
              <EmptyState
                className="m-4"
                icon={<Folder className="size-5" />}
                title={m.settings_worktree_empty_title()}
                description={m.settings_worktree_empty_description()}
              />
            ) : (
              <>
                <SettingsTableHead className="grid-cols-[2.4fr_110px_100px_90px_32px]">
                  <span>{m.settings_worktree_column_worktree()}</span>
                  <span>{m.settings_worktree_column_state()}</span>
                  <span>{m.settings_worktree_column_unmerged()}</span>
                  <span className="text-right">{m.settings_worktree_column_size()}</span>
                  <span />
                </SettingsTableHead>
                {analysis.worktrees.map((worktree) => (
                  <SettingsTableRow
                    key={worktree.path}
                    className="grid-cols-[2.4fr_110px_100px_90px_32px]"
                  >
                    <span className="flex min-w-0 flex-col">
                      <span className="truncate font-medium text-foreground">
                        {worktreeName(worktree)}
                      </span>
                      <span className="truncate font-mono text-[11px] leading-4 text-tx3">
                        {worktree.branch || m.settings_worktree_detached()}
                      </span>
                    </span>
                    <WorktreeStateTags worktree={worktree} />
                    <span className="text-xs tabular-nums text-tx2">
                      {worktree.unmergedCommits > 0
                        ? m.settings_worktree_unmerged_one({ count: worktree.unmergedCommits })
                        : "—"}
                    </span>
                    <span className="text-right text-xs tabular-nums text-tx2">
                      {formatBytes(worktree.diskBytes)}
                    </span>
                    <DropdownMenu>
                      <DropdownMenuTrigger asChild>
                        <Button
                          type="button"
                          size="icon-sm"
                          variant="ghost"
                          aria-label={m.settings_worktree_actions_aria({
                            name: worktreeName(worktree),
                          })}
                        >
                          <MenuDots className="size-4" />
                        </Button>
                      </DropdownMenuTrigger>
                      <DropdownMenuContent align="end" className="w-44">
                        <DropdownMenuItem
                          variant="destructive"
                          disabled={!isPrunable(worktree)}
                          onSelect={() => {
                            setNotice(undefined);
                            setPruneTarget(worktree);
                          }}
                        >
                          <Trash className="size-4" />
                          {m.settings_worktree_prune_action()}
                        </DropdownMenuItem>
                      </DropdownMenuContent>
                    </DropdownMenu>
                  </SettingsTableRow>
                ))}
              </>
            )}
          </SettingsCard>
        </>
      ) : (
        <SettingsCard>
          <p className="px-4 py-6 text-xs text-tx3">{m.settings_worktree_choose_hint()}</p>
        </SettingsCard>
      )}

      <Dialog
        open={pruneTarget !== undefined}
        onOpenChange={(open) => {
          if (!open) {
            setPruneTarget(undefined);
            setIncludeDirty(false);
          }
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{m.settings_worktree_prune_title()}</DialogTitle>
            <DialogDescription>
              {m.settings_worktree_prune_description({
                name: pruneTarget === undefined ? "" : worktreeName(pruneTarget),
              })}
            </DialogDescription>
          </DialogHeader>
          <label className="flex items-start gap-2 px-6 text-xs leading-5 text-foreground">
            <input
              type="checkbox"
              className="mt-0.5 size-3.5 [accent-color:var(--ac)]"
              checked={includeDirty}
              onChange={(event) => setIncludeDirty(event.target.checked)}
            />
            <span>{m.settings_worktree_prune_include_dirty()}</span>
          </label>
          {prune.error ? (
            <p className="px-6 text-[11px] text-err">{describeConnectError(prune.error)}</p>
          ) : null}
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              disabled={prune.isPending}
              onClick={() => setPruneTarget(undefined)}
            >
              {m.common_cancel()}
            </Button>
            <Button
              type="button"
              variant="destructive"
              disabled={prune.isPending}
              onClick={() => void runPrune()}
            >
              {prune.isPending ? (
                <Loader2 className="size-3.5 animate-spin" />
              ) : (
                <Trash className="size-3.5" />
              )}
              {prune.isPending
                ? m.settings_worktree_pruning()
                : m.settings_worktree_prune_confirm()}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </section>
  );
}
