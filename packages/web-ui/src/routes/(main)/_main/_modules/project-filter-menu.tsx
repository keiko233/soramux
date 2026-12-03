// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMemo, useState } from "react";
import AddFolder from "~icons/solar/add-folder-linear";
import Check from "~icons/solar/check-circle-bold";
import Filter from "~icons/solar/filter-linear";
import Folder from "~icons/solar/folder-2-linear";
import Search from "~icons/solar/magnifer-linear";
import DashedSquare from "~icons/solar/stop-linear";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "../../../../components/ui/dropdown-menu";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import { m } from "../../../../paraglide/messages.js";
import { ProjectBadge } from "./project-badge";
import { NO_PROJECT_KEY, type ProjectFilter } from "./use-project-filter";

export interface ProjectFilterOption {
  readonly projectId: string;
  readonly name: string;
}

function Mark({ active }: { readonly active: boolean }) {
  return active ? <Check className="ml-auto size-4 shrink-0 text-ac" aria-hidden="true" /> : null;
}

export function ProjectFilterMenu({
  options,
  hasUnassigned,
  filter,
  onAddProject,
}: {
  readonly options: readonly ProjectFilterOption[];
  readonly hasUnassigned: boolean;
  readonly filter: ProjectFilter;
  readonly onAddProject: () => void;
}) {
  const [query, setQuery] = useState("");
  const allIds = useMemo(
    () => [
      ...options.map((option) => option.projectId),
      ...(hasUnassigned ? [NO_PROJECT_KEY] : []),
    ],
    [hasUnassigned, options],
  );
  const needle = query.trim().toLowerCase();
  const visible = options.filter((option) => option.name.toLowerCase().includes(needle));
  const filtered = filter.selection !== null;
  const isSelected = (projectId: string) => filter.selection?.has(projectId) ?? true;

  return (
    <DropdownMenu onOpenChange={(open) => (open ? undefined : setQuery(""))}>
      <Tooltip>
        <TooltipTrigger asChild>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={m.sidebar_filter_projects()}
              className={cn(
                "relative text-tx2 hover:bg-s3 hover:text-tx",
                filtered && "text-ac hover:text-ac",
              )}
            >
              <Filter className="size-4" aria-hidden="true" />
            </Button>
          </DropdownMenuTrigger>
        </TooltipTrigger>
        <TooltipContent>{m.sidebar_filter_projects()}</TooltipContent>
      </Tooltip>
      <DropdownMenuContent align="start" className="w-64 p-1">
        <label className="mb-1 flex h-9 items-center gap-2 border-b border-ac px-2">
          <Search className="size-4 shrink-0 text-tx3" aria-hidden="true" />
          <input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => event.stopPropagation()}
            placeholder={m.sidebar_filter_projects_search()}
            aria-label={m.sidebar_filter_projects_search()}
            className="min-w-0 flex-1 bg-transparent text-[13px] text-tx outline-none placeholder:text-tx3"
          />
        </label>
        <DropdownMenuItem onSelect={onAddProject}>
          <AddFolder />
          {m.sidebar_add_project()}
        </DropdownMenuItem>
        <DropdownMenuItem
          onSelect={(event) => {
            event.preventDefault();
            filter.showAll();
          }}
        >
          <Folder />
          {m.sidebar_all_projects()}
          <Mark active={!filtered} />
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <div className="max-h-72 overflow-y-auto">
          {visible.map((option) => (
            <DropdownMenuItem
              key={option.projectId}
              onSelect={(event) => {
                event.preventDefault();
                filter.toggle(option.projectId, allIds);
              }}
            >
              <ProjectBadge name={option.name} colorKey={option.projectId} />
              <span className="min-w-0 flex-1 truncate">{option.name}</span>
              <Mark active={filtered && isSelected(option.projectId)} />
            </DropdownMenuItem>
          ))}
          {hasUnassigned && m.sidebar_no_project_group().toLowerCase().includes(needle) ? (
            <DropdownMenuItem
              onSelect={(event) => {
                event.preventDefault();
                filter.toggle(NO_PROJECT_KEY, allIds);
              }}
            >
              <DashedSquare />
              <span className="min-w-0 flex-1 truncate">{m.sidebar_no_project_group()}</span>
              <Mark active={filtered && isSelected(NO_PROJECT_KEY)} />
            </DropdownMenuItem>
          ) : null}
        </div>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
