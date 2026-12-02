// SPDX-License-Identifier: AGPL-3.0-or-later

import { ArrowUp, ChevronDown, Folder, HardDrive, Paperclip, Monitor } from "lucide-react";
import { useClusterInfo } from "../../../../api/cluster";
import { useProjects } from "../../../../api/workspace";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { useMainShell } from "./main-shell";

function MachineChip({ name, onClick }: { readonly name: string; readonly onClick: () => void }) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="inline-flex h-7 items-center gap-1.5 rounded-lg border border-border px-2 text-[13px] text-foreground/90 transition-colors hover:border-border/80 hover:bg-accent"
    >
      <span className="size-1.5 rounded-full bg-success" aria-hidden="true" />
      <span className="max-w-40 truncate">{name}</span>
      <ChevronDown className="size-3 text-muted-foreground" />
    </button>
  );
}

/**
 * Wave 1 home surface: the headline, project/machine chips, and a composer
 * shell. Wave 2 owns prompt submission, agent/model picker, and CreateSession.
 */
export function MainHome() {
  const { openProjectPicker } = useMainShell();
  const projects = useProjects();
  const cluster = useClusterInfo();
  const selectedProject = projects.data?.projects[0];
  const machine =
    cluster.data?.self?.displayName || cluster.data?.self?.clusterId || "this machine";

  return (
    <div className="flex min-h-0 flex-1 flex-col items-center px-6 pt-[18vh]">
      <div className="flex w-full max-w-composer flex-col items-center">
        {selectedProject === undefined ? (
          <>
            <h1 className="flex flex-wrap items-center justify-center gap-2.5 text-center text-[28px] font-medium leading-tight tracking-[-0.02em] sm:text-[30px]">
              <span>What should we do on</span>
              <button
                type="button"
                onClick={openProjectPicker}
                className="inline-flex h-10 items-center gap-2 rounded-[10px] border border-border bg-card px-3 text-[28px] font-medium transition-colors hover:bg-accent sm:text-[30px]"
                aria-label={`Change machine, current: ${machine}`}
              >
                <Monitor className="size-5 text-muted-foreground" />
                <span className="max-w-72 truncate">{machine}</span>
                <ChevronDown className="size-4 text-muted-foreground" />
              </button>
              <span>?</span>
            </h1>
            <p className="mt-3.5 text-center text-sm text-muted-foreground">
              Pick a{" "}
              <button
                type="button"
                onClick={openProjectPicker}
                className="text-foreground underline decoration-muted-foreground decoration-dashed underline-offset-4 hover:decoration-foreground"
              >
                project
              </button>{" "}
              or{" "}
              <button
                type="button"
                onClick={openProjectPicker}
                className="text-foreground underline decoration-muted-foreground decoration-dashed underline-offset-4 hover:decoration-foreground"
              >
                open a folder
              </button>{" "}
              to work in a repo — or just ask.
            </p>
          </>
        ) : (
          <>
            <h1 className="flex flex-wrap items-center justify-center gap-2.5 text-center text-[28px] font-medium leading-tight tracking-[-0.02em] sm:text-[30px]">
              <span>What should we build in</span>
              <button
                type="button"
                onClick={openProjectPicker}
                className="inline-flex h-10 items-center gap-2 rounded-[10px] border border-border bg-card px-3 text-[28px] font-medium transition-colors hover:bg-accent sm:text-[30px]"
                aria-label={`Change project, current: ${selectedProject.name}`}
              >
                <Folder className="size-5 text-muted-foreground" />
                <span className="max-w-72 truncate">{selectedProject.name}</span>
                <ChevronDown className="size-4 text-muted-foreground" />
              </button>
              <span>?</span>
            </h1>
            <p className="mt-3.5 flex flex-wrap items-center justify-center gap-1.5 text-sm text-muted-foreground">
              <span>on</span>
              <MachineChip name={machine} onClick={openProjectPicker} />
              {selectedProject.repoRoot.length > 0 ? (
                <span className="font-mono text-[13px] text-muted-foreground/80">
                  {selectedProject.repoRoot}
                </span>
              ) : null}
            </p>
          </>
        )}

        <div className="mt-9 w-full rounded-2xl border border-border bg-card shadow-[0_1px_2px_rgba(0,0,0,0.4),0_8px_24px_rgba(0,0,0,0.25)]">
          <label htmlFor="main-prompt" className="sr-only">
            Task prompt
          </label>
          <textarea
            id="main-prompt"
            rows={3}
            disabled
            aria-disabled="true"
            placeholder={
              selectedProject === undefined
                ? "Ask anything, or describe a task…"
                : "Describe a task…  @ to mention files, / for commands"
            }
            className="block min-h-24 w-full resize-none bg-transparent px-4 pt-4 pb-1 text-[15px] leading-relaxed text-foreground outline-none placeholder:text-muted-foreground disabled:cursor-default"
          />
          <div className="flex items-center gap-1 px-2.5 pt-2 pb-2.5">
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Attach files or images"
              disabled
              className="text-muted-foreground"
            >
              <Paperclip className="size-4" />
            </Button>
            <button
              type="button"
              disabled
              className="flex h-8 items-center gap-2 rounded-md px-1.5 text-[13px] text-foreground/90 disabled:cursor-default"
            >
              <span className="flex size-5 items-center justify-center rounded-[5px] bg-primary text-[11px] font-semibold text-primary-foreground">
                C
              </span>
              <span>Claude Code</span>
              <span className="text-muted-foreground/50">·</span>
              <span>Agent default</span>
              <span className="text-muted-foreground/50">·</span>
              <span className="text-muted-foreground">High</span>
              <ChevronDown className="size-3.5 text-muted-foreground" />
            </button>
            <span className="flex-1" />
            <span className="mr-2 hidden text-xs text-muted-foreground/70 sm:inline">
              Wave 2 wires send
            </span>
            <Button size="icon-sm" aria-label="Send" disabled className="rounded-full">
              <ArrowUp className="size-4" />
            </Button>
          </div>
        </div>

        <div className="mt-2.5 flex w-full items-center gap-1.5 px-1 text-xs text-muted-foreground">
          <span className="inline-flex h-[26px] items-center gap-1.5 rounded-[7px] px-2">
            <GitBranchIcon />
            <span>New worktree from main</span>
            <ChevronDown className="size-3" />
          </span>
          <span className="inline-flex h-[26px] items-center gap-1.5 rounded-[7px] px-2">
            <HardDrive className="size-3.5" />
            <span>Runtime: Host</span>
            <ChevronDown className="size-3" />
          </span>
        </div>

        {selectedProject === undefined ? (
          <p className={cn("mt-3 text-center text-xs text-muted-foreground/70")}>
            Without a project the agent runs in a scratch directory on {machine}.
          </p>
        ) : null}
      </div>
    </div>
  );
}

function GitBranchIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <line x1="6" x2="6" y1="3" y2="15" />
      <circle cx="18" cy="6" r="3" />
      <circle cx="6" cy="18" r="3" />
      <path d="M18 9a9 9 0 0 1-9 9" />
    </svg>
  );
}
