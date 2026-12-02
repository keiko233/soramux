// SPDX-License-Identifier: AGPL-3.0-or-later

import { useState } from "react";
import { FolderGit2, FolderOpen, FolderPlus, GitBranch, Monitor } from "lucide-react";
import { Button } from "../../../../components/ui/button";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
} from "../../../../components/ui/command";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../../components/ui/dialog";
import { Kbd } from "../../../../components/ui/kbd";
import { ToggleGroup, ToggleGroupItem } from "../../../../components/ui/toggle-group";

/**
 * Wave-1 placeholder for the approved Project Picker. Wave 2 can replace the
 * body with the command-style recent-project browse flow without changing the
 * sidebar's `onAddProject` extension point.
 */
export function AddProjectDialog({
  open,
  onOpenChange,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const [mode, setMode] = useState<"recent" | "folders">("recent");

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[620px] gap-0 overflow-hidden p-0">
        <DialogHeader className="border-b border-border px-4 py-3.5">
          <div className="mb-1 flex size-9 items-center justify-center rounded-lg border border-border bg-card">
            <FolderPlus className="size-4 text-muted-foreground" />
          </div>
          <DialogTitle>Choose where to work</DialogTitle>
          <DialogDescription>
            Pick a recent project or open a folder on this machine. Registering the selection
            arrives in wave 2.
          </DialogDescription>
        </DialogHeader>

        <div className="px-4 pt-3">
          <ToggleGroup
            type="single"
            value={mode}
            onValueChange={(next) => {
              if (next === "recent" || next === "folders") {
                setMode(next);
              }
            }}
            aria-label="Project source"
            className="w-fit"
          >
            <ToggleGroupItem value="recent">Recent</ToggleGroupItem>
            <ToggleGroupItem value="folders">Folders</ToggleGroupItem>
          </ToggleGroup>
        </div>

        <Command className="bg-transparent">
          <CommandInput
            placeholder={
              mode === "recent"
                ? "Search projects, or type a path…"
                : "Filter folders, or paste a path…"
            }
          />
          <CommandList className="max-h-[360px]">
            <CommandEmpty>No matching projects.</CommandEmpty>
            <CommandGroup heading={mode === "recent" ? "Recent on this machine" : "Folders"}>
              <CommandItem disabled>
                <FolderGit2 className="text-muted-foreground" />
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-[13px]">Recent projects appear here</span>
                  <span className="truncate font-mono text-[11px] text-muted-foreground">
                    ListProjects will feed this list
                  </span>
                </span>
                <GitBranch className="text-muted-foreground" />
              </CommandItem>
            </CommandGroup>
            <CommandSeparator />
            <CommandGroup heading="Actions">
              <CommandItem disabled>
                <FolderOpen className="text-muted-foreground" />
                <span className="flex-1">Open folder on this machine…</span>
                <Kbd>⌘O</Kbd>
              </CommandItem>
              <CommandItem disabled>
                <Monitor className="text-muted-foreground" />
                <span className="flex-1">No project — just chat</span>
              </CommandItem>
            </CommandGroup>
          </CommandList>
          <div className="flex items-center gap-3 border-t border-border px-4 py-2.5 text-[11px] text-muted-foreground">
            <span className="inline-flex items-center gap-1.5">
              <Kbd>↑↓</Kbd> navigate
            </span>
            <span className="inline-flex items-center gap-1.5">
              <Kbd>⏎</Kbd> select
            </span>
            <span className="inline-flex items-center gap-1.5">
              <Kbd>esc</Kbd> close
            </span>
          </div>
        </Command>

        <div className="mx-4 mb-4 rounded-lg border border-dashed border-border bg-card/60 px-4 py-2.5 text-center text-xs text-muted-foreground">
          Project picker actions are wired in wave 2.
        </div>

        <DialogFooter className="border-t border-border px-4 py-3">
          <Button variant="outline" size="sm" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button size="sm" disabled title="Wave 2 wires RegisterProject and the folder picker">
            Open folder…
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
